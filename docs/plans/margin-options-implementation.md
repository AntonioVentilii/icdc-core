# Implementation plan: options on the margin model

Design phase 3 of [`docs/risk/margin-model.md`](../risk/margin-model.md) (section 15): "The premium paid at trade time, and `Call` and `Put` settlement and margin rebuilt on this model, with tests that prove both sides of every position." It builds on the three plans before it: [`margin-phase-1-implementation.md`](margin-phase-1-implementation.md), [`margin-phase-2-implementation.md`](margin-phase-2-implementation.md) and [`margin-phase-3-implementation.md`](margin-phase-3-implementation.md).

**A note on the number.** The file called `margin-phase-3-implementation.md` is the third plan and covers marks, the rest of the design's phase 2. This plan is named after its content to avoid a second "phase 3": it is the design's own phase 3.

**Status.** Approved by the maintainer on 6 December 2026, with the five decisions of section 1.2 as written here. Built by the PR that carries this plan.

**The principle behind the decisions.** The clearing is built to its final design, with no stopgap. When something an action depends on does not exist yet, the action is refused with an explicit error that names what it needs. The design orders its phases so that what is needed comes first.

**What changes for users.**

1. The buyer of a `Call` or a `Put` pays the premium to the seller when the trade executes, in the internal USD of the series' balance domain.
2. An option reserves no margin per position. A long is paid for. A short is margined on the whole account by liquidation and risk-based initial margin (phases 5 and 6 of the design), and by nothing else.
3. Until those run, **no trade or order may open or grow a short `Call` or `Put`**: it is refused with `ShortOptionRequiresMarginEngine`. A short may be reduced or closed. A long can be bought only from a holder who is selling one. Every long needs a short, and no short can be opened, so in practice options only trade to close until phases 5 and 6.
4. At expiry the long receives the payoff and the short pays it. The two legs of every contract sum to zero.
5. At the upgrade to this release, option positions opened by the earlier rule are closed with no cashflow, those frozen for a transfer included, and resting option orders are cancelled, once.

**What does not change.** `Binary`, `Categorical` and `Linear` series, in trading, margin and settlement. The oracle fixing as the settlement price. Equity (cash plus collateral, no unrealized profit), withdrawals, deleveraging-only mode, the marks and everything that publishes them.

## 1. Decisions

### 1.1 Settled by the design

1. **The buyer pays the premium to the seller at trade time** (sections 4 and 10.2: "Today neither side pays and both lock collateral; this changes").
2. **A long option needs no cash beyond the premium** (section 4), so it reserves nothing.
3. **Sellers are margined** (section 4) by the margin of the account: section 10.1 replaces the per-position reservation with `equity_after_trade >= IM_after_trade`, phase 5 builds liquidation and phase 6 the risk-based initial margin.
4. **Positions settle against the oracle fixing** (section 10.6): `max(S - K, 0)` per contract for a call, `max(K - S, 0)` for a put, in USD. The index at expiry is not used: the fixing is what the series' resolution clause names, and an index exists only for some underlyings.
5. **An account with negative equity at settlement** goes to the waterfall in phase 5 (section 10.6). Until then the solvency check of `prepare_settlement_impl` stays as it is.

### 1.2 Decided on 6 December 2026

1. **Where the premium moves.** In `AccountState::cash_balances_usd` of the series' balance domain: the buyer's balance goes down by the premium and the seller's up by the same figure, in the same message that changes the two positions. The figure is one number, `qty x price` in USD base units with the price rounded up to `USD_DECIMALS`, exactly what a resting buy order blocked for it. It is computed with checked arithmetic from the scaling of the price on (`checked_scale_price`), so a price too large to scale is an error, never a wrapped figure. The buyer passes the existing check on post-trade equity (`ensure_post_trade_margin`): equity after the premium must cover the reserved margin after the trade. Equity counts collateral with its haircut, so a buyer holding only collateral ends with a negative cash balance backed by that collateral, as a realised loss does today.
2. **No interim margin for a short option.** A short option is margined by liquidation and risk-based initial margin and by nothing that stands in for them: no full collateral on a put, no cap on a call, no formula. Until both run, a change of position that ends more short than it started is refused with a dedicated error, `ShortOptionRequiresMarginEngine`, which says that the action needs phases 5 and 6. Reducing and closing a short are allowed. The condition is one function, `risk::margin_engine_active`, that phases 5 and 6 switch on; every path that can grow a short asks it. The reason is the design's own order of phases: margin for sellers is phase 6, liquidation phase 5, and "margin is never reduced before the machinery to liquidate exists" (section 15).
3. **A long option is not counted in equity** until the margin engine consumes marks, which is phase 6. Section 4 counts a long option "at mark in equity"; the mark enters equity with the engine that margins on it, together with section 5.3 (a model mark never becomes withdrawable cash). This is the order of the phases, not a different rule: until then a long option is worth nothing to its account until it is sold or settles.
4. **Settlement fees are charged on the long's payoff only.** The insurance and protocol fees are a share of what a position receives at settlement. A short option receives nothing (it pays), so it is charged none.
5. **Positions and orders open at the upgrade.** Once, behind a stored marker: every resting order on a `Call` or `Put` series is cancelled and the margin it blocked released, and every open option position is closed with no cashflow and its reserve released. Nobody paid a premium for those positions, so nobody is owed one. A position frozen for a transfer is a position held outside the book until another clearing accepts it, so the proofs of option positions are dropped in the same step.

## 2. Scope

### 2.1 Margin

`get_required_margin` for `Call` and `Put` is zero for any position at any price: nothing is reserved per position (decisions 1.1.2 and 1.2.2).

### 2.2 The gate on short options

`check_short_option(series, changes, margin_engine_active)` in `trade/rules.rs`, next to `check_deleveraging_only` and with the same shape: each change is a position `(before, after)`, and it refuses one with `after < 0` and `after < before` on a `Call` or `Put` series while the engine is not active. `risk::margin_engine_active()` is the one place that says whether it is. It is called by:

- `execute_trade_impl`, for the buyer and the seller of every trade (limit and market fills, matched trades);
- `submit_limit_order`, for the position the order would leave if it filled whole, so a sell from a flat account does not rest;
- `freeze_position_for_transfer`, on the clearing a position leaves: a short option is not frozen, so no proof is issued that the other clearing would refuse. The position stays where it is. The endpoint now answers with `FreezePositionForTransferResult` (`Ok` with the proof, or with nothing when there is no such position; `Err` with the reason), where it returned an optional proof and could not say why there was none;
- `accept_position_transfer`, so a transfer cannot bring a short in. The check runs before the position entry is created, so a refusal leaves nothing behind.

A sell order that only reduced its maker's long when it was placed is checked again at each fill, like every trade: if the long is gone by then, the fill is refused and the order rests untouched. A `Social` series moves no cash and is not gated.

### 2.3 The trade

`apply_trade` already computes, for each party, a cash delta and a reserved-margin delta, checks both parties, then mutates. For an option:

- the cash delta is the premium (`get_trade_premium`): paid by the buyer, received by the seller, one figure (decision 1.2.1);
- the mark-to-market term (`old margin - old margin at the trade price`) is zero by construction, since an option reserves nothing at any price. Profit and loss on an option is realised by the premiums themselves: bought at 5 and sold at 7 leaves 2 in cash.

`Binary`, `Categorical` and `Linear` trades go through the same function with a premium of zero and are unchanged; `Social` series move no cash and reserve nothing, as today.

### 2.4 Orders

A resting order blocks `get_order_reserve`: the margin of the position it would open plus, for a buy, the premium it will pay. For an option that is the premium for a buy and nothing for a sell; for the other payoffs it is their margin, as before. A fill releases the filled share (`submit_market_order_impl`) in the same message that pays the premium. No price bound is added for options: a premium is cash paid in full at the trade, so no price can leave a leg short of what it owes.

### 2.5 Settlement

`get_settlement_value` returns a signed value: what the position receives, or pays when negative. For an option the long's value is `qty x unit payoff` and the short's is the same amount with a minus sign; the other payoffs are never negative and keep their figures. Each payoff type has its own arm. Through the existing `cashflow = value - reserved margin - fees` the long receives the payoff and the short pays it. Fees are a share of the positive part of the value (decision 1.2.4), which for the other payoffs is the whole value, as before.

### 2.6 Position transfers

`accept_position_transfer` keeps calling `get_required_margin` and so reserves by the new rule, behind the gate of section 2.2. No premium moves on a transfer: it moves a position between clearings, it is not a trade.

## 3. Parameters

None.

## 4. Pull requests

One PR: this plan and the clearing change. The trade and the settlement change together: a premium paid at the trade with the earlier settlement, or the reverse, would leave positions the two halves read differently. The registry is not touched.

## 5. Files

| File                                                                    | Content                                                                                                                                               |
| ----------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------- |
| `src/clearing/src/payoffs/{mod,utils}.rs`                               | `get_trade_premium`, `get_order_reserve`, option margin, the signed `get_settlement_value`, `checked_scale_price`                                     |
| `src/clearing/src/risk/mod.rs`                                          | `margin_engine_active`                                                                                                                                |
| `src/clearing/src/trade/rules.rs`, `types/trade.rs`                     | `check_short_option` and its error `ShortOptionNeedsMarginEngine`                                                                                     |
| `src/clearing/src/trade/service.rs`                                     | The gate in `execute_trade_impl`, the premium in `apply_trade`                                                                                        |
| `src/clearing/src/api/trade/{api,errors,results}.rs`                    | The gate and the order reserve in the order paths and the transfers; `TradeError::ShortOptionRequiresMarginEngine`, `FreezePositionForTransferResult` |
| `src/clearing/src/api/settlement/api.rs`                                | The signed value and the fee base                                                                                                                     |
| `src/clearing/src/migrations/options.rs`, `memory.rs`, `types/state.rs` | The upgrade step and its marker (section 7)                                                                                                           |
| `src/clearing/src/api/trade/tests/options.rs`                           | The unit tests of section 8                                                                                                                           |
| `src/clearing/tests/it/options.rs`, `tests/it/utils/`                   | The integration tests of section 8; `add_option_series` on `TradeHelperTrait`                                                                         |
| `src/clearing/clearing.did`                                             | Regenerated                                                                                                                                           |
| `docs/ai/{domain,patterns,reusability,migrations,testing}.md`           | Options in the domain rules, the gate as a pattern, the new shared functions, the marker, the tests                                                   |

Three unit tests used a `Call` series as a stand-in for "any series" (`trade/service.rs`, `api/trade/api.rs`) or asserted the earlier option margin (`payoffs/mod.rs`). The first two now use a `Linear` series, which still reserves on both sides as they assume; the third asserts the new margin.

## 6. Endpoints

No new endpoint. Changed behaviour of `submit_limit_order`, `submit_market_order`, `submit_matched_trade`, `freeze_position_for_transfer`, `accept_position_transfer` and `settle_series` on `Call` and `Put` series. One new `TradeError` variant, `ShortOptionRequiresMarginEngine { series_id }`, and a new return type for `freeze_position_for_transfer`, `FreezePositionForTransferResult`: both are incompatible Candid changes, so the PR carries the breaking-change marker.

## 7. Storage and upgrade

- `StableState.options_on_margin_model: Option<bool>`, an `opt` field: absent in a blob written before this change, `Some(true)` in every blob written from it on. No other persisted type changes shape: `Position`, `LimitOrder`, `SettlementPosition` and `Series` stay as they are, and an option position holds `reserved_margin_usd = 0`.
- `restore_state` passes the decoded state through `migrations::options::move_options_to_margin_model`, a pure function of the state: without the marker it cancels option orders, closes option positions, releases what both held, drops the proofs of option positions in `frozen_transfers` and sets the marker; with it, it returns the state unchanged (rule 15). It reads the state's `series` for the payoff type; a position, a proof or an order whose series the state does not know is left alone.
- A settlement plan already built for an option series when the upgrade lands is applied as built: its cashflows were computed by the rule in force when the fixing arrived.

## 8. Tests

Unit, on the pure functions (`payoffs/mod.rs`):

- Margin: long, short and flat, call and put, at several prices: always zero.
- The premium: rounding up, both signs of the quantity, prices with more and fewer decimals than `USD_DECIMALS`, zero for the other payoffs and for `Social`, overflow as an error, including a price too large to scale (and the checked scaling against the plain one in `payoffs/utils.rs`). The order reserve: the premium for a buy, nothing for a sell, the margin for the other payoffs.
- Settlement value for **both sides of every position**: long and short, call and put, in, at and out of the money, several quantities; each pair of legs sums to zero; rounding applied alike to both; `Social` moves nothing.

Unit, on the trade with state (`api/trade/tests/options.rs`), each asserting cash, reserved margin and position of **both** parties:

- every shape of trade (open, increase, reduce, close, a flip on each side, a buyer covering against a seller adding), for calls and puts, at two prices: the buyer pays the premium, the seller receives it, the two sum to zero, nothing is reserved. The shapes a gate refuses today are proven through the accounting function directly, so the figures are right before the gate opens;
- a round trip realises the difference of the premiums, for the long and for the short;
- a buyer without the premium, and a buyer whose equity is reserved elsewhere: rejected, neither account changed; with exactly the premium the trade goes through;
- the gate: every shape through `execute_trade_impl`, refused exactly when the seller ends more short, with nothing changed; the pure check on each kind of change, with the engine active and not, on other payoffs and on `Social`;
- a replayed trade id moves nothing twice (rule 15);
- freezing for a transfer: a short option is refused and stays in place with no proof issued, a long is frozen, a short of another payoff is frozen, and a short option is frozen once the engine is active;
- a resting buy blocks the premium and pays it as it fills, partly then fully; a resting sell of a long blocks nothing; a fill that would grow a short on either side leaves the order and both accounts untouched; cancelling releases the premium;
- settlement through the pipeline, both legs, at five fixings; fees on the long's payoff only;
- a conservation loop: 25 pseudo-random sequences of 40 trades among four accounts for each kind, then settlement at six fixings with and without fees. Every trade leaves the total cash and the total position unchanged and reserves nothing; settlement takes out of the accounts exactly the fees it charges.

Unit, upgrade (`migrations/options.rs`): a state written by the earlier rule is restored (option positions closed, reserves and blocked margin released, the proof of a frozen option dropped and that of another payoff kept, cash and other payoffs untouched); a second run changes nothing; a state with the marker keeps its options; a blob written before decodes without the marker.

Integration (PocketIC, `tests/it/options.rs`):

- no call opens a short: a sell order, a market sell into a resting buy and a matched trade are refused with the dedicated error on a put and on a call, and both accounts stay as they were; the buy order blocks its premium and gives it back;
- both legs end to end: with a long and a short of each option in place, freezing the short for a transfer is refused, the short buys back through the book and through a matched trade, a replayed trade moves nothing, the short may not grow again, and the put settles in the money with the long paid, less the fees, what the short pays;
- the upgrade: a state with option positions and a resting option order by the earlier rule, and a binary position on each side, is upgraded: options closed, the proof of a frozen short dropped, margin back, the binary untouched, later upgrades change nothing.

No call of the canister opens a short today, and no endpoint was added to make one for the tests. The two integration tests that need one write it where an upgrade reads it: they take the state the canister saved to stable memory, add the positions, and upgrade without running `pre_upgrade`. Only a test harness can write a canister's stable memory.

## 9. Deviations from the design

- **Options trade only to close until phases 5 and 6** (decision 1.2.2). The design lists options as phase 3 and the margin that lets a seller open as phase 6; this phase builds the accounting and leaves the opening of shorts to the phase that margins them.
- **A long option does not count in equity until phase 6** (decision 1.2.3), where section 4 counts it at mark.
- **Option settlement fees are charged on the long's payoff only** (decision 1.2.4); the design does not say.
- **Open option positions are closed at the upgrade** (decision 1.2.5); the design does not cover the transition.
- **No daily variation margin** (section 10.3): an option's profit and loss moves into cash through premiums and at settlement. The daily settlement comes with the heartbeat of phase 5.
- **A transfer of a position is gated like a trade** (section 2.2), and **a `Social` option is not gated**: the design mentions neither.
