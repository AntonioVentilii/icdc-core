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
6. `mint` on the minter takes a request key and the time the request was created: a call that repeats both repeats the same mint.
7. Redeeming a complete set is recorded as a `Redeemed` event, which shows in the trade history and counts in the leaderboard.
8. A transfer is sent only on a ledger whose history the clearing can read: an ICRC-3 ledger or the ICP ledger. On any other, a new deposit or withdrawal is refused with `LedgerHistoryUnsupported`.

**What does not change.** The margin check of a withdrawal, the pinned asset of a plan, the operation guard, the cached-fee protocol of a transfer, the custody sweep of an account reassignment (section 2.7), trading and settlement.

## 1. Decisions

Each is the option chosen, then the runner-up in one line.

### Decision 1 (to confirm): what identifies a transfer

The accounts it debits and credits, the spender when it is a `transfer_from` (and none when it is not), the amount, the memo and the `created_at_time`. The fee is left out: the ledger's fee may change between two attempts of one plan, and the transfer is the same one. The memo is the SHA-256 of the kind of plan and of its key (`transfer_memo`): 32 bytes, which every ICRC-1 ledger accepts, the same on every attempt and different for every plan.

Runner-up: a random memo stored in the plan. A memo derived from the key needs no randomness and can be recomputed by an operator from the plan alone.

### Decision 2 (to confirm): where the ledger's history is read

From the ledger itself, following the archives it points at. Two readers exist, and they feed one search:

- **ICRC-3**, `icrc3_get_blocks`: the ICRC-1 ledgers of the ledger suite (the `vUSD` ledger, the ck ledgers).
- **The ICP ledger**, `query_blocks`: it does not offer ICRC-3 (it lists ICRC-1, ICRC-2 and ICRC-21). Its blocks hold account identifiers, so a transfer is matched by the identifiers derived from the two ICRC accounts, the amount, `icrc1_memo` and `created_at_time`.

Runner-up: the index canister of each ledger (`get_account_transactions`). It would need a second principal per asset, it lags the ledger, and its answer is not the ledger's.

### Decision 2a (to confirm): the reader is chosen from what the ledger offers

The ledger is asked, not configured (`resolve_history`): one that lists `ICRC-3` in `icrc1_supported_standards` is read through ICRC-3; otherwise one that answers `query_blocks` is read as the ICP ledger. The answer is kept per ledger (`LEDGER_HISTORIES`, persisted), so a ledger is asked once, before its first transfer. A ledger that offers neither is not remembered as such: it is asked again next time, since an upgrade may add what is missing.

Runner-up: a flag on the asset's configuration. A controller could set it against what the ledger offers, and it would change a shared saved type for something the ledger can say itself.

### Decision 2b (to confirm): no transfer on a ledger whose history cannot be read

Before the first attempt of a plan, the clearing checks that the ledger's history can be read. If not, nothing is sent: the deposit, withdrawal or Treasury withdrawal is refused with `AssetError::LedgerHistoryUnsupported`, which says what the ledger was asked, what was reserved is released and the plan is removed. A transfer whose lost answer could never be resolved is therefore never created. `HistoryUnavailable` is left for a plan that already has an unresolved attempt and a ledger that cannot be read at that moment (unreachable, or sent before this release on a ledger with neither reader). The EVM handler has no reader, so it answers the same refusal; EVM transfers were not built before either.

Runner-up: let the transfer go and keep the plan pending if its answer is lost. The plan could then stay pending for ever.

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

### Decision 9 (to confirm): the minter's request key and time

`MintParams` gains two required fields: `request_key` (1 to 32 bytes) and `created_at_time_ns`. The caller keeps both and sends both again on a retry. The key is the memo of the ledger transfer and the time its `created_at_time`, so a retry is the same transfer and the ledger deduplicates it. A key is bound to its recipient, amount and time.

The minter keeps a request for `MINT_REQUEST_RETENTION_NS` (seven days) from its `created_at_time_ns`, to answer a retry with the recorded block and to hold the key to its first parameters. It drops older records, and refuses a request that old (or one ahead of its clock beyond a minute). A request is accepted exactly as long as its record would be kept, so a request whose record is gone can never mint again, whatever the ledger's own window is: the store is bounded and replay stays closed. The ledgers refuse such a transfer as too old well before seven days. When the ledger refuses a transfer as too old before any answer was recorded, the error says where to look on the ledger. The minter does not read the ledger's history itself.

Runner-up: the minter sets the time at the first call and never drops a record. The store would grow with every mint for ever, in the heap and in every upgrade.

### Decision 10 (to confirm): the redemption event

One `Redeemed` event per redemption. Its `qty` is the signed cash the redemption realised, as the `qty` of a `Settled` event is, and its `price` is the value of one set. `EventType::realises_cash` names the two kinds once, and the leaderboard index, its rebuild and the accuracy query read it.

Runner-up: a `Settled` event. A reader of the history could not tell an early redemption from the settlement of the series.

### Decision 11 (to confirm): a deposit id is bound to its asset and amount

A call that repeats a deposit id with another asset or amount is refused with `DepositIdInUse`, as a withdrawal id already is. The plan's transfer is sent again unchanged and looked up as it was sent.

Runner-up: letting the latest call decide the amount. The search would then look for a transfer other than the one that was sent.

### Decision 12 (to confirm): a deposit keeps the asset of its first attempt

`DepositPlan` pins the `Asset` (network and ledger) before its first attempt, as the withdrawal plans do, and every later pass searches and resends there, whatever the asset's configuration says by then.

Runner-up: read the configuration on every pass. A pass after a change of configuration would search another ledger for a transfer that was sent to the first.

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

`assets/icrc/history.rs`: `resolve_history(ledger)`, `find_transfer(ledger, identity, from_block)` and the pure `search_page`. A block that was not returned has not been searched: the search stops at the first gap. A log shorter than a block already seen is refused, since it is not the same log. The two readers are `history/icrc3.rs` and `history/icp.rs`: each reads one page, archives included, and says for every block whether it is the transfer (`block_matches`).

`AssetHandler` gains `send`, `find`, `ensure_history` and `probe_expired`. The EVM handler answers the last three with `LedgerHistoryUnsupported`.

### 2.4 The handler

`IcrcHandler::transfer` and `transfer_from` carry the memo, record the block of every receipt (`note_ledger_block`) and report `TooOld` as `AssetError::TransferExpired`, a typed variant the driver reads.

### 2.5 Deposits, withdrawals, the Treasury

`deposit_collateral`, `withdraw_collateral_for` and `withdraw_fund_inner` call `drive_transfer` where they called the handler. The reservation of a withdrawal moves into `reserve_withdrawal`, unchanged. `cancel_fund_withdrawal` becomes an update that awaits the ledger (Decision 8).

### 2.6 The minter

`mint` claims the request (`claim_mint_request`, which also drops the records past the retention), answers with the recorded block when there is one, holds the key while it awaits the ledger (`MintInFlight`), and records the block of an accepted transfer or of a duplicate.

### 2.7 What is left as it is

The custody sweep of an account reassignment re-reads the ledger balance of the old subaccount on every attempt and moves exactly what it finds. It already resolves an unknown outcome by looking at the ledger, so it keeps a fresh `created_at_time` per attempt and no memo.

## 3. Endpoints

Candid changes, all in this PR:

- `clearing`: `cancel_fund_withdrawal` is now an update that calls the ledger (same signature). New error variants: `TransferUnresolved` on `DepositCollateralError`, `WithdrawCollateralError`, `WithdrawFundError` and `CancelFundWithdrawalError`; `DepositIdInUse`; `AlreadyPaid` and `AssetNotFound` on `CancelFundWithdrawalError`; `TransferExpired` and `LedgerHistoryUnsupported` on `AssetError`. New `EventType::Redeemed`. The plans returned by `list_stalled_withdrawals` carry `trace`.
- `minter`: `MintParams.request_key` and `MintParams.created_at_time_ns` are required.

New variants in returned types and a new required field in an argument are incompatible changes: the commit is marked `!` with a `BREAKING CHANGE:` footer.

## 4. Storage and upgrade

- Every new field of a saved type is optional (`trace`, and on `DepositPlan` `uncertain_attempts`, `transfer_retry` and `asset`; `StableState::ledger_tips` and `ledger_histories`), so an earlier blob decodes without a migration.
- `migrations/idle_plans.rs` drops, once, the plans that are `Planned` and hold nothing. A second run finds none.
- The minter saves `(config, requests)`; the requests are optional on restore, so state saved with the config alone restores.

## 5. Tests

Unit:

- `assets/reconcile.rs`: what a failed attempt means (refused first attempt, failed in transit, refusal after an unknown attempt, too old after an unknown attempt, a plan without attempt history); the trace of a new plan and of a plan sent before traces.
- `assets/icrc/history.rs`: the search stops at the first gap, a shorter log is refused.
- `assets/icrc/history/icrc3.rs`: the block of the transfer matches, the fee is not part of the identity, a default subaccount written out or left out, a `transfer_from` only with its spender, every other field, a transfer sent without a memo.
- `assets/icrc/history/icp.rs`: the account identifier against a known one, a default subaccount, the block of the transfer, a `transfer_from` only with its spender, every other field, a block as the ledger encodes it (with the fields and operations the search does not read), the index of a block in its range.
- `types/plans.rs`: a deposit keeps the asset of its first attempt.
- `assets/icrc/handler.rs`: `TooOld` is reported as expired.
- `types/plans.rs`: a stalled plan is listed and still retried.
- `api/collateral/api.rs`, `api/admin/api.rs`: the release of a reservation, the plans the resume picks, the cancel that needs no ledger.
- `migrations/idle_plans.rs`: what is dropped and kept, and the second run.
- `api/trade/tests/categorical.rs`: the redemption event and its cash, at a gain, at par, and refused.
- `minter`: the request key, its bounds, the key held by one call, a request whose record was dropped is refused, a request from the future, the earlier saved state.

Integration (PocketIC, the real ledger):

- `collateral::a_retry_within_the_window_pays_once` and `a_lost_answer_is_found_in_the_history_after_the_window`: the transfer executed and its answer was lost (the clearing is put back to what it knew before the answer); the history finds it, no refund, nothing sent twice.
- `collateral::a_transfer_the_history_does_not_hold_is_given_back_after_the_window`: the ledger stayed away past its window; the heartbeat gives the amount back and removes the plan.
- `collateral::a_deposit_is_credited_once_from_the_ledger_history`.
- `collateral::the_ledger_calls_an_old_transfer_too_old_whatever_the_balance`: the property `probe_expired` relies on.
- `collateral::ledger_rejection_refunds_the_withdrawal`: a refused withdrawal frees its id.
- `reassign::a_refused_withdrawal_does_not_block_a_reassignment`.
- `minter::a_retried_mint_mints_once`, `a_mint_whose_answer_was_lost_is_deduplicated_by_the_ledger` and `a_request_older_than_the_retention_mints_nothing_more`.
- `ledger_history`, each on an ICRC-3 ledger and on the ICP ledger (the wasm `scripts/download.icp.sh` fetches), with ledgers that archive after 20 blocks: a lost answer found in a block already moved to an archive, after the window; a transfer the history does not hold given back; a deposit whose answer was lost credited once (the transfer carries the clearing as its spender); and the ICP ledger calls an old transfer too old whatever the balance.
- `trade::a_redemption_shows_in_the_history_and_the_leaderboard`.

## 6. Treasury withdrawals do not reach the ledger as the code stands

The Treasury holds its fees in the internal asset (`vUSD`). `withdraw_fund` looks the asset up in `COLLATERAL_ASSETS`, the internal asset is not listed there, and it cannot be: `register_icrc_asset` refuses the internal ledger and `update_collateral_asset` traps for an ICRC asset. So `withdraw_fund` refuses a Treasury withdrawal before a plan exists, and no fund withdrawal reaches a ledger. This PR does not change that.

It follows that `cancel_fund_withdrawal` on a plan that sent a transfer has no integration test: no endpoint can create such a plan. The cancel is covered by the unit tests of `cancel_without_ledger`, by the unit tests of the driver it shares with withdrawals, and by the integration tests of the ledger property it relies on, on both kinds of ledger.

## 7. Files

- `src/shared/src/types/asset/errors.rs`, `src/shared/src/types/minter.rs`
- `src/clearing/src/types/{payment,plans,event,state,account,leaderboard}.rs`
- `src/clearing/src/assets/{reconcile.rs,asset/handler.rs,asset/params.rs,icrc/handler.rs,icrc/history.rs,icrc/history/icrc3.rs,icrc/history/icp.rs}`
- `src/clearing/src/api/{collateral,admin}/{api,errors}.rs`, `src/clearing/src/api/trade/api.rs`, `src/clearing/src/api/leaderboard/api.rs`, `src/clearing/src/api/metrics/api.rs`
- `src/clearing/src/memory.rs`, `src/clearing/src/migrations/{mod,idle_plans}.rs`
- `src/minter/src/{lib.rs,state/mod.rs,state/memory.rs}`
- `src/clearing/tests/it/{collateral,reassign,trade,minter,ledger_history}.rs` and `utils/`
- `docs/ai/{patterns,domain,reusability,testing}.md`, `docs/ai/leaderboard-standings-query.md`, `docs/architecture/flows.md`

## 8. Docs

`docs/ai/patterns.md` (Plan, Execute, Finalise), `docs/ai/domain.md` (withdrawal), `docs/ai/reusability.md` (the new shared pieces), `docs/ai/testing.md` (the ledger fixtures), `docs/ai/leaderboard-standings-query.md` (`Redeemed`).

## 9. Follow-ups

1. The custody sweep of a reassignment could carry a memo so an operator can tell its transfers apart on the ledger; it needs none to be safe (section 2.7).
2. Listing the internal asset so that a Treasury withdrawal can reach its ledger (section 6) is a design question of its own.
