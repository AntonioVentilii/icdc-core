# Implementation plan: checked amounts

Every money amount and every quantity in the clearing is computed with checked arithmetic, and a value that does not fit is refused with an explicit error. It builds on the plans before it, the latest being [`margin-options-implementation.md`](margin-options-implementation.md), which introduced the checked premium of an option.

**Status.** Written with the PR that carries it. The decisions of section 1 are marked "to confirm": each names the option taken and the runner-up.

**The principle behind the decisions.** The clearing is built to its final design, with no stopgap. A figure is either exact or the action that needs it is refused with an error that says so. Nothing wraps, nothing saturates upwards, and no figure stands in for one that does not fit.

**What changes for users.**

1. An order, a trade, a mint or a redemption of complete sets carries at most `10^18` contracts. A larger quantity is refused with `QuantityExceedsMaximum`, which carries the maximum.
2. A request whose figures do not fit the integer range (a notional, a margin, a premium, a balance, a fee, an equity) is refused with the `MathOverflow` of its path, and nothing changes.
3. A complete set of a categorical series reserves exactly one unit per set, and the positions of the set carry all of it: the first outcome takes what does not divide evenly by the number of outcomes.
4. `submit_matched_trade` refuses an amount to unblock that does not fit `u128`.

**What does not change.** Every figure that fits: margins, premiums, payoffs, fees, equity and the value of collateral are the same numbers, rounded the same way. The one exception is the margin of the outcome positions of a complete set (point 3), which moves by less than one base unit per outcome.

## 1. Decisions (to confirm)

**Decision 1: where the helpers live.** In the clearing, `src/clearing/src/utils/amounts.rs`, with the error `AmountOverflow` in `src/clearing/src/types/errors.rs`. Only the clearing computes amounts: the registry holds definitions and the minter passes a `Nat` to a ledger. `payoffs/utils.rs` keeps the scaling of prices and builds on the helpers. Runner-up: the `shared` crate, which would be right the day a second canister computes amounts.

**Decision 2: the maximum quantity is a global constant.** `MAX_ORDER_QTY = 10^18` in `src/clearing/src/trade/rules.rs`, enforced by `check_quantity` on every path that takes a quantity from a caller. It is derived from the integer range: amounts are signed 128-bit integers, a little over `10^38`; the bound gives the quantity 18 digits and leaves 20 for the price of one contract in base units (up to `10^16` USD at `USD_DECIMALS`), so the notional of any admitted request at such a price fits. A price above that is refused by the checked arithmetic of the path. The bound limits a request, not a holding: a position may pass it through several trades, and the sum is checked. Runner-up: a field of the per-series `TradingRules`. Those are a venue's admission policy: optional, set per engine in the registry, and applied only to orders that open exposure on `Binary` and `Categorical` series. A bound that protects the arithmetic must hold on every series, every payoff and every path, whether or not a venue set rules.

**Decision 3: which errors.** Two new variants, `TradeError::QuantityExceedsMaximum { max }` and `MigrationError::SourceStateChanged` (decision 5). A figure that does not fit uses the variants the error enums already have: `CommonError::MathOverflow` (inside `TradeError::Common` and `MigrationError::Common`) and the `MathOverflow` of `SettlementError`, the collateral errors and `AccountStateError`. Runner-up: a new variant per enum that names the figure; callers can do nothing different with the name, and each would be one more incompatible Candid change.

**Decision 4: the remainder of a complete set goes to the first outcome.** `split_exactly(total, n)` gives every outcome `total / n` and the first outcome of the series, in the order the series lists them, `total % n` more. Runner-up: one base unit to each of the first `total % n` outcomes. Both add up; the first is one rule that a reader can check by hand, and the difference is below one base unit (0.0001 USD) per outcome.

**Decision 5: a release of reserved margin still stops at zero.** A reservation that grows is checked. One that is released (a fill, a cancellation, a settlement, a redemption) is floored at zero, as before. A domain migration is the exception: it moves the amounts its plan recorded, so a source domain that holds less than the plan (an asset balance or the reserved margin) is refused with `MigrationError::SourceStateChanged` and nothing moves. Runner-up: refuse a release larger than the reservation. That would be the strict reading, but an account holding less than it is asked to release could then never close its position without an operator; the invariant of section 2.5 is what keeps the two equal, and its tests are what would show a difference.

**Decision 6: equity is a `Result`.** `calculate_equity_usd`, `calculate_raw_equity_i128` and `get_available_margin_usd` return `Result<_, AmountOverflow>`, and every action that reads equity is refused when it does not fit. `aggregate_total_equity` answers a list of principals and keeps its return type: a principal whose equity does not fit is left out of the answer. Runner-up for that query: an answer per principal that is a figure or a reason, as `get_marks` gives; it changes the return type of a query a venue already reads.

**Decision 7: settlement accounting stops where a cash balance does not fit.** `prepare_settlement_impl` checks every figure before it removes a position, including the cash balance each account will end with. The accounting then runs over several messages, and balances can move in between, so `apply_settlement_accounting_logic` checks again and returns `SettlementError::MathOverflow` with its cursor on that position. The caller stores the plan before it returns the error, so the positions already applied are never applied again, and the plan resumes from there. Runner-up: rely on the check of the plan and on the trap of the release profile; a trap would roll back the batch and hide the reason.

**Decision 8: a refund that does not fit is not booked.** When a withdrawal's transfer is proven not to have happened (`TransferOutcome::NotExecuted`, [`ledger-transfer-reconciliation-implementation.md`](ledger-transfer-reconciliation-implementation.md)), the amount goes back to the balance it was reserved from, or to the fund, and the plan is removed. A balance that would not fit the amount back is left as it is and the plan is kept with its reservation, so a later call sends the transfer again: `withdraw_collateral`, `withdraw_fund` and `cancel_fund_withdrawal` return `MathOverflow`. Runner-up: saturate, which would write a figure that is not the sum.

**Decision 9: reporting aggregates are not amounts.** The traded volume of a series, the candles and the leaderboard totals are derived indexes, rebuilt from the event log at every upgrade and read by queries. They saturate (`SeriesVolumeAggregate::record` already did; `PnlAggregate::record` now does), so a statistic can never stop a trade or a settlement. The sums of the metrics endpoint are left as they are, behind the trap of the release profile. Runner-up: typed errors on those queries.

**Decision 10: no reconciliation of earlier complete sets.** An account that minted complete sets before this change keeps, in its reserved margin, the remainder of each mint that no position carries: at most `outcomes - 1` base units per mint. This plan does not add an upgrade step for it. Runner-up: a one-shot step in `restore_state` that sets each account's reserved margin to the sum of its positions and resting orders. It needs the balance domain of every position, which the saved state knows only for series still cached, so it is better decided on its own with the state of the deployed canisters in hand. Until then the invariant of section 2.5 holds for every account that has not minted before the upgrade, and for every mint after it.

**Decision 11: `overflow-checks = true` in the release profile**, for the three canisters. Requested by the task; recorded here with its cost (section 3).

## 2. Scope

### 2.1 The helpers

`src/clearing/src/utils/amounts.rs`, each returning `Result<_, AmountOverflow>`:

| Function                      | What it computes                                                     |
| ----------------------------- | -------------------------------------------------------------------- |
| `add`, `mul`, `sum`           | unsigned amounts                                                     |
| `add_signed`, `sub_signed`    | signed amounts and quantities                                        |
| `signed`                      | an unsigned amount as a signed one                                   |
| `pow10`                       | a power of ten                                                       |
| `notional`                    | a quantity times a unit value, fitting a signed amount               |
| `apply_reserved_delta`        | a reservation after a signed change (decision 5)                     |
| `split_exactly` (cannot fail) | shares that add up to the amount (decision 4)                        |
| `collateral_value`            | a balance of a collateral asset in USD, before and after its haircut |

`AmountOverflow` converts into every error enum of a money path (`CommonError`, `TradeError`, `SettlementError`, `PayoffError`, `DepositCollateralError`, `WithdrawCollateralError`, `AccountStateError`, `MigrationError`), so a call site is `add(a, b)?`. `PayoffError` converts into `TradeError` and `SettlementError`: a figure that does not fit becomes their `MathOverflow`, and call sites use `?`.

### 2.2 One of each

- **One `scale_price`.** The unchecked `scale_price` and `checked_scale_price` become one checked `scale_price`, used by every caller (`payoffs/mod.rs`, `trade/service.rs`, `api/trade/api.rs`).
- **One valuation of collateral.** The formula `amount x price x (1 - haircut) / 10^decimals` was written three times (equity in `types/margin.rs`, the account view in `account/service.rs`, the value of a withdrawal in `api/collateral/api.rs`). It is now `collateral_value`, with the same rounding, and the three read it.
- **One check of a quantity.** `check_quantity` replaces the four copies of "quantity must be positive" and adds the maximum.

### 2.3 Paths

| Path                                             | What is checked                                                                                                                                                                                  |
| ------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| Payoffs (`payoffs/`)                             | scaling, unit payoff, settlement value, required margin, premium, order reserve, settlement fee                                                                                                  |
| Trade (`trade/service.rs`)                       | new quantities, mark to market, premium, reserved delta, the cash and the reservation each party ends with, post-trade equity                                                                    |
| Orders (`api/trade/api.rs`)                      | the quantity (also the one a fill derives from a resting order), the position the order would leave, the reserve, the reservation after it, the remaining quantity and reserve of a partial fill |
| Matched trades                                   | the quantity, the amounts to unblock                                                                                                                                                             |
| Position transfers                               | the quantity after the transfer, its margin, the reservation after it                                                                                                                            |
| Complete sets                                    | the quantity, the cost, the reservation, each position's quantity and margin, the released margin and the cash on redemption                                                                     |
| No-arbitrage checks                              | every scaled price, the sum of the best bids                                                                                                                                                     |
| Settlement (`api/settlement/api.rs`)             | value, fees, cashflow, fee totals, net payoff, the cashflow and the cash of each account, post-settlement equity, the funds after their fees                                                     |
| Collateral (`api/collateral/api.rs`)             | the credited balance of a deposit, the value of a withdrawal, equity before and after it, the refunded balance                                                                                   |
| Equity (`types/margin.rs`, `account/service.rs`) | each collateral value, the total, the available margin                                                                                                                                           |
| Domain migration (`api/migration/api.rs`)        | the balances, the cash and the reservation of the destination domain                                                                                                                             |
| Funds (`api/admin/api.rs`)                       | the refund of a fund withdrawal                                                                                                                                                                  |
| Marks (`risk/`)                                  | already `Fixed`, whose operations are checked; no amount is produced outside it                                                                                                                  |

### 2.4 Compute, then write

A checked operation can fail, so it runs before anything is written. Four functions are shaped that way by this plan:

- `apply_trade` computes what the trade leaves each party with (`leg_outcome`: quantity, position margin, cash, reservation) and checks both parties, then writes both. The two blocks of buyer and seller code are one function called twice.
- `mint_complete_set_logic` checks the account and builds every position before it writes the reservation and the positions. A series with no outcomes is refused before anything is reserved.
- `accept_position_transfer` computes the position and the reservation before it writes them.
- `migrate_domain` builds the account after the move on a copy and writes it when every figure fits.

### 2.5 The invariant

What an account reserves in a balance domain equals the sum of what its positions there reserve plus what its resting orders there block. `mint_complete_set_logic` splits the cost of the sets with `split_exactly`, so the outcome positions carry all of what the account reserves for them. The invariant is added to `docs/ai/domain.md` and asserted by the tests after mint and after redemption.

## 3. Wasm size

Release wasms from `npm run build`, before this change and with it, both measured before the ledger transfer reconciliation was merged into this branch. Registry and minter are not otherwise changed, so their difference is the flag alone; the clearing's difference includes the code of this plan.

| Canister | Before (bytes) | After (bytes) | Change | Before, gzip | After, gzip | Change |
| -------- | -------------- | ------------- | ------ | ------------ | ----------- | ------ |
| clearing | 6,200,599      | 6,233,299     | +0.53% | 1,241,356    | 1,245,586   | +0.34% |
| registry | 2,344,074      | 2,363,316     | +0.82% | 518,174      | 523,876     | +1.10% |
| minter   | 1,082,631      | 1,104,643     | +2.03% | 292,232      | 297,548     | +1.82% |

## 4. Endpoints and Candid

No new endpoint and no changed signature. `TradeError` gains `QuantityExceedsMaximum`, which is an incompatible Candid change for the results that carry it (`submit_limit_order`, `submit_market_order`, `submit_matched_trade`, `cancel_limit_order`, `freeze_position_for_transfer`, `accept_position_transfer`, `mint_complete_set`, `redeem_complete_set`), and `MigrationError` gains `SourceStateChanged` (`migrate_domain`), so the PR carries the breaking-change marker.

## 5. Storage and upgrade

No persisted type changes shape, and no upgrade step is added (decision 10).

## 6. Tests

Unit, the helpers (`utils/amounts.rs`): each operation exact at `u128::MAX`, `i128::MAX` and `i128::MIN` and refused one past them; `notional` with the largest quantity and the largest unit value, and a product that fits `u128` but not a signed amount; `apply_reserved_delta` in both directions; `split_exactly` adding up for many amounts and counts, `u128::MAX` included; `collateral_value` against figures computed by hand, with a product that only fits because the intermediate is unbounded, and refused when the result or the power of ten does not fit.

Unit, scaling (`payoffs/utils.rs`): both directions and both roundings, the largest values that fit, and what does not.

Unit, with state (`api/trade/tests/checked_amounts.rs`):

- `check_quantity` at zero, at the maximum and past it, and the derivation of the maximum;
- complete sets of two, three and seven outcomes: the invariant after each mint and each redemption, and nothing left after the last;
- a mint, a redemption and a market order over the maximum: `QuantityExceedsMaximum`, nothing changed; the same for a market order that would take the whole of a resting order larger than the maximum;
- a categorical series that lists no outcome: minting and redeeming a set are both refused (one shared check, `complete_set_outcomes`);
- a domain migration retried after its source holds less than the plan recorded: `SourceStateChanged`, nothing moved, and it completes once the source matches (`api/migration/api.rs`);
- a trade whose notional does not fit, a price that does not scale and an amount to unblock that does not fit: `MathOverflow`, neither account changed, no trade recorded;
- a position that would pass `i128::MAX`: refused;
- settlement accounting with a cash balance that would not fit: the error, the cursor on that position, the earlier position applied once, and the same on a second call.

Unit, existing: the categorical lifecycle scenario asserted the cash that the earlier split produced (one base unit that no position carried); it now asserts the exact figures, and the two accounts end with what they started with between them.

Integration (PocketIC, `tests/it/checked_amounts.rs`):

- a quantity over the maximum is refused with `QuantityExceedsMaximum` on a limit order, a matched trade, a mint and a redemption, and changes nothing; the maximum itself is judged on margin;
- a matched trade and a limit order whose notional does not fit are refused with `MathOverflow` and change nothing;
- a complete set of three outcomes: the reserved margin of the account equals the sum of its positions after each mint and each redemption, the first outcome carries the remainder, and minting and redeeming at par costs nothing.

## 7. Docs

`docs/ai/patterns.md` gains "Amounts"; `docs/ai/reusability.md` lists the helpers, the one `scale_price`, `check_quantity` and `AmountOverflow`; `docs/ai/domain.md` gains the two invariants; `docs/ai/testing.md` adds the limits of the integer range to the mandatory coverage; `docs/ai/structure.md` names the new helper file; `docs/ai/pr-and-ci.md` lowers the function-length ratchet from 238 to 149 lines (`add_series_impl` in the registry is now the longest), which the shorter `apply_trade` allows.
