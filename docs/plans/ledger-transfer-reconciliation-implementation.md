# Implementation plan: ledger transfers that are idempotent and reconciled

**Goal.** Every token transfer the clearing or the minter asks a ledger to make is idempotent, and a transfer whose outcome is unknown is resolved by looking at the ledger, never by assuming that it did not happen.

**Status.** Written and built by the PR that carries this plan. The decisions of section 1 are the author's and are marked "to confirm".

**The principle behind the decisions.** The clearing is built to its final design, with no stopgap. When something an action depends on does not exist yet, the action is refused with an explicit error that names what it needs.

**What changes for users.**

1. A deposit, a withdrawal and a Treasury withdrawal send the same transfer on every attempt: same accounts, amount, memo and `created_at_time`. The ledger deduplicates a resend.
2. When the answer to a transfer is lost, the next pass first looks for the transfer in the ledger's history. Found, the plan is recorded as paid. The reserved amount is given back only when the transfer is proven not to have happened.
3. Until then the plan stays pending, and both the refusal (`TransferUnresolved`) and the plan (`trace.pending`) say why.
4. A request that ends before any transfer leaves no plan behind, so it does not keep an account from being reassigned.
5. `cancel_fund_withdrawal` asks the ledger before it gives anything back to the fund.
6. `mint` on the minter takes a request key: a call that repeats a key repeats the same mint.
7. Redeeming a complete set is recorded as a `Redeemed` event, which shows in the trade history and counts in the leaderboard.

**What does not change.** The margin check of a withdrawal, the pinned asset of a plan, the operation guard, the cached-fee protocol of a transfer, the custody sweep of an account reassignment (section 2.7), trading and settlement.

## 1. Decisions

Each is the option chosen, then the runner-up in one line.

### Decision 1 (to confirm): what identifies a transfer

The accounts it debits and credits, the amount, the memo and the `created_at_time`. The fee is left out: the ledger's fee may change between two attempts of one plan, and the transfer is the same one. The memo is the SHA-256 of the kind of plan and of its key (`transfer_memo`): 32 bytes, which every ICRC-1 ledger accepts, the same on every attempt and different for every plan.

Runner-up: a random memo stored in the plan. A memo derived from the key needs no randomness and can be recomputed by an operator from the plan alone.

### Decision 2 (to confirm): where the ledger's history is read

From the ledger itself, through ICRC-3 `icrc3_get_blocks`, following the archives it points at. It is what the ICRC-1 ledgers of the ledger suite offer (the `vUSD` ledger, the ck ledgers), and it is the ledger's own record. A ledger that does not offer it fails the read with an error that names the method, the plan stays pending with `HistoryUnavailable`, and nothing is given back or sent again.

Runner-up: the index canister of each ledger (`get_account_transactions`). It would need a second principal per asset, it lags the ledger, and its answer is not the ledger's.

**This gate is wide for one ledger.** The ICP ledger on mainnet does not offer ICRC-3 (it lists ICRC-1, ICRC-2 and ICRC-21 and reads history through `query_blocks`). Deposits and withdrawals on it work as long as every answer arrives; a transfer on it whose answer is lost stays pending until a reader for `query_blocks` exists. That reader is the follow-up of section 9. The test suite deploys the ICRC-1 ledger for every asset, `ICP` included.

### Decision 3 (to confirm): what proves that a transfer did not happen

One of two things, and nothing else:

1. The ledger refused the only attempt that could have moved funds (a decoded rejection of the first attempt).
2. The ledger said that the transfer can no longer execute, by refusing it as `TooOld`, and its history, searched to a tip read after that answer, does not hold it. A ledger's clock does not go back, so no later block can hold it either.

A refusal of a resend while an earlier attempt is unresolved proves nothing about the earlier attempt, so the plan stays pending (`RefusedWhileUnresolved`) until the ledger calls the transfer too old. The window is never assumed from a constant: only the ledger's own `TooOld` closes it.

Runner-up: treating the transfer as absent as soon as one search of the history does not find it. An attempt still in flight could land after the search.

### Decision 4 (to confirm): search first, then send again

A pass on a plan with an unresolved attempt searches the history from where the last pass stopped, and sends the transfer again only when the history up to the tip does not hold it. The ledger's deduplication stays as the second line: it covers an attempt that lands between the search and the resend.

Runner-up: send again first and rely on `Duplicate`. A resend whose fee was refreshed after a `BadFee` is a different transfer for the ledger's deduplication, so deduplication alone does not cover it.

### Decision 5 (to confirm): where the search starts

At the index after the highest block the ledger has returned to the clearing as a receipt (`LEDGER_TIPS`, kept per ledger and persisted). A transfer sent later lands at or above it. A plan whose attempts were sent before this release has no such bound and is searched from the start of the log. The search runs in bounded passes (10 requests to the ledger, 2,000 blocks asked for in each) and records how far it got on the plan, so a long history is read over several passes.

Runner-up: asking the ledger for its log length before the first attempt of every plan. It adds a call, and a way to fail, to every withdrawal that would otherwise succeed in one call.

### Decision 6 (to confirm): a plan that ends without a transfer is removed

A deposit the ledger refused, a withdrawal refused before or by the ledger, a Treasury withdrawal the fund cannot cover, and any plan whose transfer is proven not to have happened: the plan is removed once what it held is released. Its id is free again, and a later request under it is a new request, checked from scratch. Plans of this kind left by earlier releases are dropped once at the upgrade (`migrations/idle_plans.rs`).

Runner-up: a `Failed` status kept on the plan. It would add a state to every reader of `PlanStatus` for a record nothing reads.

### Decision 7 (to confirm): the resume never gives a plan up

The automatic resume of withdrawals keeps its exponential backoff and its ceiling of four hours, and goes on at that pace. A plan with ten passes or more is still listed by `list_stalled_withdrawals`, and it is still retried. A ledger that stayed away for a day is then settled without a person: the resend is refused as too old, the history is searched, and the amount is given back or the receipt recorded.

Runner-up: stop after ten attempts and leave the plan to an operator, as before. The operator would have nothing to do but trigger the same pass.

### Decision 8 (to confirm): cancelling a fund withdrawal never sends

`cancel_fund_withdrawal` cancels at once a plan that never sent a transfer. For one that did, it searches the ledger's history. Found: the plan is recorded as paid and the cancel answers `AlreadyPaid` with the block. Not found: it asks the ledger whether the transfer can still execute, without sending it (`probe_expired`: a transfer with the plan's `created_at_time` from a subaccount that holds nothing; `TooOld` is the ledger's word on the time alone). Too old and not in the history: the fund is refunded. Otherwise the cancel is refused with `TransferUnresolved` and nothing changes.

Runner-up: a flag on the plan that stops the resume from paying it. The transfer already sent could still land, so the flag could not make the cancel final either.

### Decision 9 (to confirm): the minter's request key

`MintParams` gains a required `request_key` of 1 to 32 bytes. The first call with a key sets the `created_at_time` of its transfer, and the key is the transfer's memo. The minter keeps every request under its key, with its block once known, and never prunes them: a key whose record was dropped would mint a second time. A key is bound to its recipient and amount. When the ledger refuses the transfer as too old before any answer was recorded, the key mints nothing further and the error says where to look on the ledger. The minter does not read the ledger's history itself.

Runner-up: an optional key. A mint without a key could not be retried safely, which is the case this change removes.

### Decision 10 (to confirm): the redemption event

One `Redeemed` event per redemption. Its `qty` is the signed cash the redemption realised, as the `qty` of a `Settled` event is, and its `price` is the value of one set. `EventType::realises_cash` names the two kinds once, and the leaderboard index, its rebuild and the accuracy query read it.

Runner-up: a `Settled` event. A reader of the history could not tell an early redemption from the settlement of the series.

### Decision 11 (to confirm): a deposit id is bound to its asset and amount

A call that repeats a deposit id with another asset or amount is refused with `DepositIdInUse`, as a withdrawal id already is. The plan's transfer is sent again unchanged and looked up as it was sent.

Runner-up: letting the latest call decide the amount. The search would then look for a transfer other than the one that was sent.

## 2. Scope

### 2.1 The trace of a transfer

`TransferTrace` (`types/payment.rs`), an optional field of `DepositPlan`, `WithdrawalPlan` and `FundWithdrawalPlan`: the memo, the first block not searched yet, whether the ledger has called the transfer too old, and why the transfer is still pending. `PendingReason` lists the reasons: `OutcomeUnknown`, `RefusedWhileUnresolved`, `HistoryUnavailable`, `Reconciling`, `NotInHistoryYet`.

`TransferPlan` (`types/plans.rs`) is what the three plans share: the `created_at_time`, the memo, the record of attempts (`TransferState`) and `store`.

### 2.2 The driver

`assets/reconcile.rs`:

- `drive_transfer(plan, route)` runs one pass and answers `Executed(block)`, `NotExecuted(error)` or `Pending(reason)`. The plan is stored before every await.
- `reconcile_transfer(plan, route)` resolves without sending, for a cancel.

The caller books the outcome: a receipt, a release with the removal of the plan, or nothing.

### 2.3 The history reader

`assets/icrc/history.rs`: `find_transfer(ledger, identity, from_block)` and the pure `block_matches` and `search_page`. A block that was not returned has not been searched: the search stops at the first gap. A log shorter than a block already seen is refused, since it is not the same log.

`AssetHandler` gains `send`, `find` and `probe_expired`. The EVM handler answers the last two with an error that says no reader exists for that network.

### 2.4 The handler

`IcrcHandler::transfer` and `transfer_from` carry the memo, record the block of every receipt (`note_ledger_block`) and report `TooOld` as `AssetError::TransferExpired`, a typed variant the driver reads.

### 2.5 Deposits, withdrawals, the Treasury

`deposit_collateral`, `withdraw_collateral_for` and `withdraw_fund_inner` call `drive_transfer` where they called the handler. The reservation of a withdrawal moves into `reserve_withdrawal`, unchanged. `cancel_fund_withdrawal` becomes an update that awaits the ledger (Decision 8).

### 2.6 The minter

`mint` claims the request (`claim_mint_request`), answers with the recorded block when there is one, holds the key while it awaits the ledger (`MintInFlight`), and records the block of an accepted transfer or of a duplicate.

### 2.7 What is left as it is

The custody sweep of an account reassignment re-reads the ledger balance of the old subaccount on every attempt and moves exactly what it finds. It already resolves an unknown outcome by looking at the ledger, so it keeps a fresh `created_at_time` per attempt and no memo.

## 3. Endpoints

Candid changes, all in this PR:

- `clearing`: `cancel_fund_withdrawal` is now an update that calls the ledger (same signature). New error variants: `TransferUnresolved` on `DepositCollateralError`, `WithdrawCollateralError`, `WithdrawFundError` and `CancelFundWithdrawalError`; `DepositIdInUse`; `AlreadyPaid` and `AssetNotFound` on `CancelFundWithdrawalError`; `TransferExpired` on `AssetError`. New `EventType::Redeemed`. The plans returned by `list_stalled_withdrawals` carry `trace`.
- `minter`: `MintParams.request_key` is required.

New variants in returned types and a new required field in an argument are incompatible changes: the commit is marked `!` with a `BREAKING CHANGE:` footer.

## 4. Storage and upgrade

- Every new field of a saved type is optional (`trace`, and on `DepositPlan` `uncertain_attempts` and `transfer_retry`; `StableState::ledger_tips`), so an earlier blob decodes without a migration.
- `migrations/idle_plans.rs` drops, once, the plans that are `Planned` and hold nothing. A second run finds none.
- The minter saves `(config, requests)`; the requests are optional on restore, so state saved with the config alone restores.

## 5. Tests

Unit:

- `assets/reconcile.rs`: what a failed attempt means (refused first attempt, failed in transit, refusal after an unknown attempt, too old after an unknown attempt, a plan without attempt history); the trace of a new plan and of a plan sent before traces.
- `assets/icrc/history.rs`: the block of the transfer matches, the fee is not part of the identity, a default subaccount, every other field, a transfer sent without a memo, the search stops at the first gap, a shorter log is refused.
- `assets/icrc/handler.rs`: `TooOld` is reported as expired.
- `types/plans.rs`: a stalled plan is listed and still retried.
- `api/collateral/api.rs`, `api/admin/api.rs`: the release of a reservation, the plans the resume picks, the cancel that needs no ledger.
- `migrations/idle_plans.rs`: what is dropped and kept, and the second run.
- `api/trade/tests/categorical.rs`: the redemption event and its cash, at a gain, at par, and refused.
- `minter`: the request key, its bounds, the key held by one call, the earlier saved state.

Integration (PocketIC, the real ledger):

- `collateral::a_retry_within_the_window_pays_once` and `a_lost_answer_is_found_in_the_history_after_the_window`: the transfer executed and its answer was lost (the clearing is put back to what it knew before the answer); the history finds it, no refund, nothing sent twice.
- `collateral::a_transfer_the_history_does_not_hold_is_given_back_after_the_window`: the ledger stayed away past its window; the heartbeat gives the amount back and removes the plan.
- `collateral::a_deposit_is_credited_once_from_the_ledger_history`.
- `collateral::the_ledger_calls_an_old_transfer_too_old_whatever_the_balance`: the property `probe_expired` relies on.
- `collateral::ledger_rejection_refunds_the_withdrawal`: a refused withdrawal frees its id.
- `reassign::a_refused_withdrawal_does_not_block_a_reassignment`.
- `minter::a_retried_mint_mints_once` and `a_mint_whose_answer_was_lost_is_deduplicated_by_the_ledger`.
- `trade::a_redemption_shows_in_the_history_and_the_leaderboard`.

## 6. Not covered by an integration test

`cancel_fund_withdrawal` on a plan that sent a transfer. The Treasury holds its fees in the internal asset, and that asset is not listed as collateral, so `withdraw_fund` refuses it before a plan exists: no endpoint can bring a fund withdrawal to the ledger in the test suite today. The cancel is covered by the unit tests of `cancel_without_ledger`, by the unit tests of the driver it shares with withdrawals, and by the integration test of the ledger property it relies on.

## 7. Files

- `src/shared/src/types/asset/errors.rs`, `src/shared/src/types/minter.rs`
- `src/clearing/src/types/{payment,plans,event,state,account,leaderboard}.rs`
- `src/clearing/src/assets/{reconcile.rs,asset/handler.rs,asset/params.rs,icrc/handler.rs,icrc/history.rs}`
- `src/clearing/src/api/{collateral,admin}/{api,errors}.rs`, `src/clearing/src/api/trade/api.rs`, `src/clearing/src/api/leaderboard/api.rs`, `src/clearing/src/api/metrics/api.rs`
- `src/clearing/src/memory.rs`, `src/clearing/src/migrations/{mod,idle_plans}.rs`
- `src/minter/src/{lib.rs,state/mod.rs,state/memory.rs}`
- `src/clearing/tests/it/{collateral,reassign,trade,minter}.rs` and `utils/`
- `docs/ai/{patterns,domain,reusability,testing}.md`, `docs/ai/leaderboard-standings-query.md`, `docs/architecture/flows.md`

## 8. Docs

`docs/ai/patterns.md` (Plan, Execute, Finalise), `docs/ai/domain.md` (withdrawal), `docs/ai/reusability.md` (the new shared pieces), `docs/ai/testing.md` (the ledger fixtures), `docs/ai/leaderboard-standings-query.md` (`Redeemed`).

## 9. Follow-ups

1. A history reader for the ICP ledger's `query_blocks` (Decision 2), with the ICP ledger in the test fixture.
2. The custody sweep of a reassignment could carry a memo so an operator can tell its transfers apart on the ledger; it needs none to be safe (section 2.7).
