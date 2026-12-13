# Patterns

The patterns `icdc-core` really uses, each with an example to copy, and the anti-patterns found in the code, named so nobody copies them. Where the code holds two styles, the one on this page wins. The economic rules behind them are in [`domain.md`](domain.md).

## Endpoints

### Thin endpoint, pure core

An endpoint reads the caller and the global state, does the awaits it needs, then hands everything to a synchronous function that takes its dependencies as arguments. The core can be unit-tested without canister state or a replica.

- `aggregate_lean` passes the positions map into `aggregate_lean_impl`: `src/clearing/src/api/account/api.rs:192`, core at `:198`.
- `add_series` reads caller and time, then calls `add_series_impl`: `src/registry/src/api/series.rs:56`, core at `:82`.
- `internal_execute_trade` awaits the series, then calls the synchronous `execute_trade_impl(&series, params)`: `src/clearing/src/trade/service.rs:25`, core at `:39`.

Name the core `<endpoint>_impl` (or `<endpoint>_logic` where the file already does, as `mint_complete_set_logic` in `src/clearing/src/api/trade/api.rs:1001`). A core used by more than one endpoint moves to the domain module (`trade/`, `account/`, `payoffs/`); a domain service struct (`AccountService` in `src/clearing/src/account/service.rs:14`) exists only where it already does.

### Params, Result and Error types

Each endpoint has its own types in the domain folder: `<Action>Params` in `params.rs`, `<Action>Result` in `results.rs`, `<Domain>Error` in `errors.rs`. Every one derives `CandidType, Serialize, Deserialize, Clone, Debug`.

A result is a Candid-friendly `Ok`/`Err` enum built from a Rust `Result` through `From`, so the endpoint body works with `?` and ends with `result.into()`. The `From` impl is one line, `impl_from_result!(<Result>, <Ok type or ()>, <Error>)` (`src/shared/src/types/result.rs`); write it by hand only when the value has to be transformed on the way, as `UpdateSeriesResult` boxes its series: `SubmitMatchedTradeResult` in `src/clearing/src/api/trade/results.rs:12`, used at `src/clearing/src/api/trade/api.rs:194`.

### Guards

Authorization is declared on the endpoint, never checked ad hoc inside it (public discovery queries such as `list_series`, `src/clearing/src/api/general/api.rs:9`, carry no guard on purpose): `#[update(guard = "caller_is_not_anonymous")]` (`src/clearing/src/api/trade/api.rs:161`) or `guard = "caller_is_controller"` (`:350`). The two guards every canister needs live once in `src/shared/src/guards.rs` and each canister's `guards.rs` re-exports them, so endpoints keep importing from `crate::guards`; a guard only one canister needs (`caller_is_authorized` in the minter) is defined in that canister's `guards.rs`. Role checks that need arguments (engine roles, group membership) are functions such as `has_engine_role_on` in the registry's `guards.rs`, called first thing in the endpoint.

## Privileged parameters: roles and the timelock

The risk engine (`src/clearing/src/risk/`, endpoints in `src/clearing/src/api/risk/`) sets the pattern for any API that changes privileged parameters.

- **A role is a set of principals in domain state, checked by a guard.** `RiskState::risk_admins` (`src/clearing/src/risk/state.rs`) is read by `caller_is_risk_admin` (`src/clearing/src/guards.rs`). A controller is never implicitly a role holder, and the guard rejects a controller even when its principal is in the set, so the two powers never sit on one key. An endpoint open to several roles (`caller_is_risk_admin_or_controller`) resolves the caller's role in the API layer and passes it to the state method, which decides what that role may do (`MultiplierCaller`).
- **A change that can only make the system safer applies at once; anything else goes through the generic timelock** (`src/clearing/src/risk/timelock.rs`): one `TimelockedAction` variant per kind of change, a public `PendingAction` with proposer and times, cancellation by role holders, bounds on the delay itself (`TIMELOCK_DURATION_MIN_NS`, `TIMELOCK_DURATION_MAX_NS`).
- **A pending action stores the value it changes from** (or a hash of what it changes), and execution fails with `ActionNoLongerValid` when the current state differs. Never re-apply a stale target on top of a state nobody reviewed.
- **One pending action per key** (`TimelockedAction::key`, `ActionKey`): a new proposal replaces the old one, and an immediate change in the safe direction withdraws pending actions on the same key.
- **Separate pending caps per proposing role** (`MAX_PENDING_ACTIONS`, `MAX_PENDING_CONTROLLER_ACTIONS`), so one role cannot fill the queue and block the other.
- **Every change appends to an audit log** with caller, time, and old and new values, exposed through a view type in `api/risk/results.rs` (`RiskAuditEntryView`), not the state type.
- **A price that moves value comes from an index, never from one key.** An index (`src/clearing/src/risk/index.rs`) accepts a rate only with enough sources, a timestamp later than the one it holds, and a move within its jump limit or confirmed by a later rate; staleness is computed from the clock where it matters, not flipped by a timer. A change of source starts the index over and discards rates still in flight from the old one (`source_generation`). Loosening its parameters goes through the timelock.
- **A parameter with no safe direction waits in both directions.** A money-market rate raises some marks and lowers others, so only its first setting is immediate (`RiskState::set_money_market_rate`, `src/clearing/src/risk/marks.rs`). A parameter that has defaults is compared with the defaults until it is set, so a first setting cannot loosen without the timelock (`set_mark_params`).
- **A batch query answers for each item.** `get_marks` returns one entry per series asked for, in order, each a value or a typed reason (`MarkError`); one item failing does not fail the others, and a failure is never replaced by a figure.
- **An entry of a list that only adds protection applies at once and leaves through the timelock.** A stress scenario or a stressed period (`src/clearing/src/risk/stress.rs`) is added at once, never changes, and is taken out by a pending action that records the whole entry, so the public sees what leaves. Execution fails with `ActionNoLongerValid` when the entry is no longer there.
- **A figure summed over items has no total when one item has no answer.** `get_stress_losses` answers for each underlying, a loss or a typed reason (`StressError`), and its total is absent as soon as one underlying fails: a sum that leaves something out looks complete and is not. An item the figure does not depend on (an expired series) is listed, not hidden.
- **A figure with no answer has a rule, not a default.** The target of the default fund is absent until it is computed (`RiskState::default_fund_target`), and `split_fee` says what holds then: the fund counts as below target. Write the rule for the missing case where the figure is read; never store a zero that reads as an answer.
- **An account only the canister moves.** The default fund is the cash of an account owned by the canister's own principal (`src/clearing/src/risk/waterfall.rs`). Whatever must never be withdrawn, traded or reassigned by a person is kept that way: no caller is that principal, and one predicate (`is_default_fund_account`) is asked wherever a principal names another's account.
- **What the canister does on a timer is bounded and says what it did.** A beat of the risk engine (`src/clearing/src/risk/heartbeat.rs`) reads a fixed number of accounts from a cursor kept in state, runs a fixed number of steps, starts no new step once it has used its instruction budget, and records what it did (`BeatReport`). Each step is one or more trades, each applied whole or not at all, so a beat that stops leaves nothing half done and the next one carries on. The next beat is armed before the current one runs, so a beat that traps does not stop the timer; a beat that awaits holds an `OperationGuard` (`OperationKey::Heartbeat`) across the await, and one that comes due meanwhile is skipped and counted (`skipped_beats`). A timer whose interval can shorten keeps its id and due time in volatile state (`HEARTBEAT_TIMER` in `memory.rs`), so a shorter interval re-arms it at once (`follow_heartbeat_interval`).
- **A rule the clearing applies to itself is a variant, not a flag.** The side of a trade the clearing closes is `LegCover::Reducing` (`src/clearing/src/trade/service.rs`): it must shrink the position and skips the margin check. Trades a party asks for never name it.
- **The gates of a trade are one function.** `check_trade_gates` (`src/clearing/src/trade/service.rs`) runs, for each party with its position before and after (`position_change`), every gate a fill passes: the default fund's account, a position transfer, short options, deleveraging-only and the open interest cap. `execute_trade_impl` calls it for both sides; a liquidation step calls it, with the series' window (`ensure_series_window`) and the maker's trading rules (`check_maker_rules`), for each resting order it fills, and passes over an order it refuses. A new gate goes there, never into one caller.
- **Bounds are constants next to the parameter** (`src/clearing/src/risk/params.rs`, `Bounds`); no endpoint accepts a value outside them.
- **Money-adjacent maths uses `Fixed`** (`src/clearing/src/risk/fixed.rs`), never floating point, so a figure can be reproduced exactly. A query that converts a `Fixed` that can fail returns a `Result`; never substitute a default that looks like a real figure. A function that approximates (`Fixed::exp`, `norm_cdf` in `risk/normal.rs`, `Black76` in `risk/black76.rs`) says in its doc comment how it computes and how far it can be off, keeps its constants (series length, tolerance, iteration cap) next to it, bounds every loop, and is tested against reference values computed independently, with the tolerance it documents.

## Something an action needs is not built yet

Build to the final design, with no stopgap. When an action depends on something that does not exist yet, refuse it with its own error variant that names what it needs, and put the condition in one function that the later work switches on. A short option is the example: it is margined by liquidation and risk-based initial margin, which are later phases, so `check_short_option` (`src/clearing/src/trade/rules.rs`) refuses a short that grows with `TradeError::ShortOptionRequiresMarginEngine`, and every call site passes `margin_engine_active()` (`src/clearing/src/risk/mod.rs`), the one place that says whether the engine runs. Never write the `false` at the call sites, and never invent an interim rule (a cap, a full-collateral reserve) to let the action through. The pure check takes the condition as an argument, so both answers are tested today. Refuse at the first step of a flow, before anything is committed: a position transfer is checked where it starts (`start_position_transfer`), not only where it is accepted, so nothing is offered that the other side would turn down.

## Errors

- Errors are typed enums with a doc comment per variant. Cross-cutting cases are `CommonError` (`src/clearing/src/types/errors.rs:6`); a domain error wraps it as a variant (`TradeError::Common`, `src/clearing/src/api/trade/errors.rs:14`) rather than repeating `Unauthorized` or `MathOverflow`.
- Variants carry the data the caller needs (`TradeError::SeriesNotStarted { series_id, start_ns }`), never a formatted string when a field would do. `Internal(String)` is for transport and decode failures only.
- No `unwrap()`, `expect()`, `panic!` or `unreachable!` outside tests: return the error.
- Arithmetic on amounts and quantities is checked: see [Amounts](#amounts).
- Prefer an enum to a boolean flag that switches behaviour: `SeriesAccess::{OpenExposure, ReduceExposure}` (`src/clearing/src/utils/series.rs:20`) makes every call site state its intent.

## Amounts

Every amount (USD base units, asset base units) and every quantity (contracts) is computed with checked arithmetic, and a value that does not fit is refused with a typed error. Nothing wraps, nothing saturates upwards and no figure stands in for one that does not fit.

- **Use the helpers in `src/clearing/src/utils/amounts.rs`** (`add`, `mul`, `sum`, `add_signed`, `sub_signed`, `signed`, `pow10`, `notional`, `apply_reserved_delta`, `split_exactly`, `collateral_value`), never `+`, `-`, `*`, `pow`, `as` or `cast_signed` on a figure that comes from state or from a caller. They return `AmountOverflow` (`src/clearing/src/types/errors.rs`), and every error enum of a money path converts from it (`TradeError` and `MigrationError` to `Common(CommonError::MathOverflow)`, `SettlementError`, the collateral errors and `AccountStateError` to their own `MathOverflow`), so a call site is `add(a, b)?`. A new error enum on a money path gets the same `From`.
- **A payoff error converts once.** `PayoffError` converts into `TradeError` and `SettlementError` (`From` in their `errors.rs`): a figure that does not fit becomes the `MathOverflow` of that enum, anything else an `Internal`. Call sites write `get_required_margin(...)?`, never a `map_err` of their own.
- **One scaling function.** `scale_price` (`src/clearing/src/payoffs/utils.rs`) is the only way to move a price between precisions, and it is checked.
- **One valuation of collateral.** `collateral_value` values a balance of an asset at its price, before and after its haircut. Equity (`AccountState::calculate_raw_equity_i128`), the account view (`AccountService`) and the value of a withdrawal all read it.
- **Compute everything, then write.** A checked operation can fail, so it belongs to the validation phase: compute every figure the mutation writes (new balances, new reservations, new positions) into locals, then write them. `leg_outcome` in `src/clearing/src/trade/service.rs` returns what a trade leaves each party with before `apply_trade` writes anything; `mint_complete_set_logic` does the same, and so do both ends of a position transfer (`accounts_after`, then `write_leg_changes`, in `src/clearing/src/trade/novation.rs`).
- **A mutation that runs over several messages stops where a figure does not fit.** `apply_settlement_accounting_logic` returns the error with its cursor on that position; the caller stores the plan before it propagates the error, so nothing already applied is applied twice. The pass that follows it (`resolve_settlement_defaults`) keeps its own cursor the same way.
- **A quantity from a caller starts at `check_quantity`** (`src/clearing/src/trade/rules.rs`): positive and at most `MAX_ORDER_QTY`, on every order, trade, mint and redemption, and on the size of every leg of a position transfer (`validate_legs`).
- **A release of reserved margin stops at zero** (`apply_reserved_delta`, `cancel_resting_orders`): only a reservation that grows can fail to fit.
- **A split adds up.** An amount shared between several owners is split with `split_exactly`, never by a bare division that leaves the remainder with nobody. A share of an amount (`fraction`: `amount x numerator / denominator`, rounded down) is taken once, and the other side gets the rest by subtraction (`split_fee`); when shares are rounded down one by one, what is left has a named owner (the deficit of `cover_shortfall`).
- **The release profile has `overflow-checks = true`** (`Cargo.toml`). Arithmetic the helpers do not cover (counters, indexes, reporting aggregates) panics instead of wrapping, and on the Internet Computer a panic traps the message and rolls back its state. That is the backstop, not the interface: a money path returns its typed error first.
- **Reporting aggregates are not amounts.** The traded-volume and leaderboard totals (`SeriesVolumeAggregate::record`, `PnlAggregate::record`) are derived indexes rebuilt from the event log; they saturate so that a statistic can never stop a trade or a settlement.

## State

- Each canister keeps its state in `thread_local!` `RefCell` maps declared once in `memory.rs` (`src/clearing/src/memory.rs:49`). Access is `MAP.with(|m| m.borrow())`; keep the borrow inside the closure and never hold it across an `await`.
- Upgrades serialise the whole state with Candid: `save_state` in `pre_upgrade` (`src/clearing/src/memory.rs:140`), `restore_state` in `post_upgrade` (`:203`). A new map is added to both. A derived index is not saved: it is rebuilt from its source in `restore_state` (`rebuild_series_trade_history`, `:341`).
- A persisted type changes only with a migration: [`migrations.md`](migrations.md).
- Pass the clock in: pure cores take `now: u64`; endpoints get it from `now_ns()` (`src/clearing/src/utils/system.rs:9`), which returns `0` off-chain so host tests are deterministic.

## Async safety

### Validate, then mutate

Do every await first (registry lookups, authorization), then validate and compute, then mutate, with no await in between. `submit_market_order` (`src/clearing/src/api/trade/api.rs:162`) awaits the series and the trading access, then calls the synchronous `submit_market_order_impl` (`:197`), which validates and mutates in one message.

### Plan, Execute, Finalise

Every ledger interaction runs through a durable plan stored in state, so a retry, a lost response or an upgrade resumes instead of paying twice:

1. **Plan** (no awaits): `DepositPlan::get_or_create` keyed by the caller's idempotency ID (`src/clearing/src/types/plans.rs:108`); return early if it is `Finalised`.
2. **Execute** (async, resumable): mark `Executing`, run a pass of `drive_transfer`, store the receipt.
3. **Finalise** (no awaits, idempotent): apply the accounting once and mark `Finalised`.

Reference implementation: `deposit_collateral` in `src/clearing/src/api/collateral/api.rs` (Phases A, B and C are marked in its body).

Every attempt of a plan sends the same transfer: same accounts, amount, memo (`transfer_memo`, the hash of the plan's key) and `created_at_time`, both kept on the plan, so the ledger deduplicates a resend. The endpoint does not call the handler: it hands the plan to `drive_transfer` (`src/clearing/src/assets/reconcile.rs`), which runs one pass and answers one of three things, and the endpoint books it:

- `Executed(block)`: store the receipt and finalise.
- `NotExecuted(error)`: release what the plan set aside and **remove the plan**, so its id is free and it does not stay behind as a plan in flight.
- `Pending(reason)`: change nothing and return `TransferUnresolved(reason)`; the reason is also on the plan (`trace.pending`).

A transfer whose outcome is unknown is resolved against the ledger, never assumed. A call that failed in transit or could not be decoded may have executed (`AssetError::moved_nothing` is true only for a decoded rejection), so the plan counts each attempt as uncertain before it is sent and uncounts it when the ledger refuses it (`TransferState::begin_attempt`, `attempt_refused` in `src/clearing/src/types/plans.rs`). While an attempt is uncertain, a pass first searches the ledger's history for the transfer (`find_transfer` in `src/clearing/src/assets/icrc/history.rs`, from the block recorded on the plan's `TransferTrace`), and sends it again only when the history up to the tip does not hold it. A transfer is proven not to have happened in two cases only: the ledger refused the only attempt that could have moved funds, or the ledger called it too old (`AssetError::TransferExpired`) and its history, searched to a tip read after that answer, does not hold it. The history is read through what the ledger itself offers (`resolve_history`: ICRC-3, or the ICP ledger's `query_blocks`), and a plan sends nothing on a ledger that offers neither: its first pass is refused with `AssetError::LedgerHistoryUnsupported`. A plan that already has an unresolved attempt and a ledger that cannot be read at that moment stays pending (`PendingReason::HistoryUnavailable`): never patch around it with a refund or a blind resend. A path that must not pay (a cancel) uses `reconcile_transfer`, which never sends.

A plan that stays `Executing` does not wait for a person. Settlements re-drive themselves from `post_upgrade` and a heartbeat (`resume_pending_settlements`, `start_settlement_heartbeat` in `src/clearing/src/api/settlement/api.rs`); withdrawals do the same (`resume_due_withdrawals`, `start_withdrawal_heartbeat` in `src/clearing/src/api/admin/api.rs`), running a pass only on plans that hold a reservation and no receipt, with an exponential backoff up to a ceiling (`retry_decision` in `src/clearing/src/types/plans.rs`). The resume never gives a plan up; one that stays unresolved for many passes is also listed by `list_stalled_withdrawals` (`is_stalled`). Each pass calls the same body as the endpoint (`withdraw_collateral_for`, `withdraw_fund_inner`), so it takes the same guards. A timer carries only the plan's key and checks, when it fires, that the plan still awaits its transfer (`pending_resend`, `resend_fund_withdrawal`): a call in between may have paid it or ended it. A plan pins the `Asset` it pays out in when it reserves or deducts the amount, so a later pass reaches the ledger that holds the first attempt whatever the asset's configuration says by then, and the checks that admit a new reservation (asset listed, domain allowed) are skipped for a plan that already holds one. Space the timers by `RESUME_STAGGER_STEP`. Settlement, withdrawals, fund withdrawals, domain migration and reassignment use the same `PlanStatus` (`src/clearing/src/types/plans.rs:21`). Flows: [`docs/architecture/flows.md`](../architecture/flows.md). Design and decisions: [`docs/plans/ledger-transfer-reconciliation-implementation.md`](../plans/ledger-transfer-reconciliation-implementation.md).

### One call per key across awaits

A durable plan makes a retry safe, but not two calls running at once: a second call that arrives while the first is suspended at its ledger transfer reads state the first is about to change, or drives the same plan twice. Every endpoint that moves custody takes an `OperationGuard` (`src/clearing/src/utils/operation_guard.rs`) before its first await and holds it until it returns; a second call on the same key gets an `OperationInProgress` error variant. Deposits and withdrawals key on `(user, asset)` (`OperationKey::UserAsset`), fund withdrawals and their cancellation on the request id (`OperationKey::FundWithdrawal`), a position transfer on its id (`OperationKey::PositionTransfer`), the beat of the risk engine on itself (`OperationKey::Heartbeat`). The taken keys are volatile (`IN_FLIGHT_OPERATIONS` in `memory.rs`): an upgrade drops the suspended calls and their guards together.

### Inter-canister calls

Use `Call::bounded_wait(canister, "method").with_args(...)`, map transport and decode errors to a typed error, decode with `candid_tuple`: `ask_registry` in `src/clearing/src/utils/registry.rs`. Reach for an existing wrapper in `utils/registry.rs` or the asset handlers before writing another call.

### Two canisters, one decision

When a change must happen on two canisters or on neither (a position transfer between clearings, `src/clearing/src/trade/novation.rs` and `src/clearing/src/api/trade/transfers.rs`), one of them decides and keeps its decision, and the other only follows it:

- **The caller is the canister the Internet Computer says it is.** The receiving endpoint reads `msg_caller()` and asks the registry whether that canister is one it may answer (`is_clearing`). No signed blob is carried by a third party.
- **Prepare without changing anything that cannot be undone by doing nothing.** The first canister checks, computes what the commit will do, stores it, and holds what the change touches (`prepare_transfer`, `TRANSFER_LOCKS`); every other path that could change it refuses (`ensure_position_free`). Aborting is then releasing the hold.
- **The second canister answers once and keeps the answer** under the caller and the request's id (`answer_once`): it applies the change in the message that accepts it, or records the refusal, and returns the same answer to every repeat. A way to withdraw a request (`cancel_transfer`) records a refusal the same way, so a request that arrives late is turned down.
- **A kept answer is returned before anything else is asked** (`kept_answer`): the registry is asked only to decide a new request, so the canister that was answered can always read its answer.
- **What was read before an await is checked again in the message that mutates.** `ensure_series_registered` looks for a settlement before it calls the registry, so both ends look again, with no call in between, when they prepare or accept (`ensure_offer_admissible`).
- **The first canister acts only on that kept answer.** A call that failed, timed out, or came back undecided leaves the request prepared, and it is asked again: by the endpoint, after an upgrade and on a timer (`resume_pending_transfers`, `start_transfer_heartbeat`). It never gives up on its own clock, because a request still in flight could be accepted afterwards; a deadline is enforced by the canister that decides.
- **Each state has its own variant** (`OutgoingTransferStatus`, `TransferAnswer`), and every step is a no-op on a request that already left the state it starts from, so it can run twice.
- **One call per request across awaits**: an `OperationGuard` keyed on the request id (`OperationKey::PositionTransfer`).

### Moving user state between principals

Anything that re-keys a user's state (today account reassignment, `src/clearing/src/account/reassignment.rs`) survives two hazards that durable plans alone do not cover:

- **In-flight user calls.** A call that passed its guard and is suspended at an await resumes after the re-key and would recreate state under the old principal. Every post-await mutation is guarded by a `ReassignmentGuard`: acquire it before the first await, revalidate it right before the mutation (`ReassignmentGuard::acquire`, `src/clearing/src/account/reassignment.rs:87`; `revalidate`, `:102`; in use at `src/clearing/src/api/trade/api.rs:182` and `:188`). It rejects a principal locked by a pending move, and one whose generation changed while the call was suspended.
- **On-ledger custody.** Internal balances are only half the account: collateral lives in a subaccount derived from the principal, so a re-key that does not drain it strands the funds. Re-key first, synchronously, in the same message prefix as the validation, then sweep each asset by re-reading the ledger balance and moving `balance - fee`. Deriving the amount from the ledger, never from internal accounting, is what makes a retry idempotent.

## Assets and networks

Keep network specifics behind a handler. `get_handler` picks the ICRC or EVM handler for an `Asset` (`src/clearing/src/assets/asset/handler.rs:57`) and callers only see `balance_of`, `transfer`, `transfer_from`, `get_fee`. A new network is a new handler, not a `match` in an endpoint. Design for the Internet Computer first and keep the logic network-agnostic.

## Code style

- `snake_case` for functions and variables, descriptive names, no abbreviations the domain does not use.
- Prefer standard library types, and no `unsafe` unless the owner agrees it is necessary.
- Imports in three groups (`core`/`std`, external crates, `crate::`), explicit names, no glob imports except the existing `pub use` re-exports in `mod.rs` files. Clippy's `absolute_paths` and `std_instead_of_core` are denied, so import instead of writing long paths, and take from `core` what lives there.
- Doc comments on every public item; for endpoints and pure cores, say what each argument means and what each error variant signals. Comments explain why, never what.
- Shared init configuration for scripts (token IDs, decimals, prices) lives in `scripts/init.common.sh`, nowhere else.

## Anti-patterns found in the code

Do not copy these; fix one only in its own PR.

- **Logic piled into `api.rs`.** `src/clearing/src/api/trade/api.rs` (about 1,200 lines before its tests), `src/clearing/src/api/settlement/api.rs` (about 850), `src/clearing/src/api/leaderboard/api.rs`, and `src/registry/src/api/series.rs` (650 lines) mix endpoints, validation and domain logic. New logic goes into a pure core or the domain module, not into these files.
- **God type file.** `src/shared/src/types/series.rs` (about 975 lines before its tests) holds the `Series` type, ids, params, results, errors, pagination and filters. New series-related types get their own module under `src/shared/src/types/`.
- **Repeated role predicate.** `has_engine_role` and `has_engine_role_on` (`src/registry/src/guards.rs:11`, `:26`) repeat the same check on an engine's grants.
- **Registry call boilerplate.** `ensure_series_registered` inlines its own call-and-decode body with a different error type (`src/clearing/src/utils/series.rs:81`); the yes or no calls share `ask_registry` in `src/clearing/src/utils/registry.rs`.
- **Panics in production paths.** `unwrap()` at `src/registry/src/api/engines.rs:107`, `src/clearing/src/api/admin/api.rs:210`, `src/clearing/src/api/collateral/api.rs:332`; `expect` at `src/clearing/src/types/leaderboard.rs:135`; `unreachable!()` at `src/clearing/src/payoffs/mod.rs:124`; `trap` on bad input in `canonical_id_part` (`src/registry/src/utils.rs:14`). The `expect` on `stable_save` and `stable_restore` in `pre_upgrade`/`post_upgrade` (`src/clearing/src/memory.rs:200`, `src/minter/src/lib.rs:30`) is the one accepted case: trapping there is the intended rollback.
- **Dead code kept alive** with `#[expect(dead_code, reason = "...")]`: the EVM pieces nothing calls yet, `external_evm` (`src/clearing/src/types/account.rs:41`), `eth_sign_transaction` and `send_raw_transaction` (`src/clearing/src/assets/evm/client.rs:50`, `:131`). The owner keeps them on purpose: they wait for the onboarding of external chains (Bitcoin, Ethereum and the other EVM chains, Solana and so on), and nobody wires or removes them before that work starts. It is the one accepted case; any other unused code is removed (rule 9 of the [code standard](code-standard.md)).
- **Lower layers importing `api/`.** See [`structure.md`](structure.md#dependency-direction).
