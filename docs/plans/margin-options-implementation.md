# Implementation plan: options on the margin model

Design phase 3 of [`docs/risk/margin-model.md`](../risk/margin-model.md) (section 15): "The premium paid at trade time, and `Call` and `Put` settlement and margin rebuilt on this model, with tests that prove both sides of every position." It builds on the three plans before it: [`margin-phase-1-implementation.md`](margin-phase-1-implementation.md), [`margin-phase-2-implementation.md`](margin-phase-2-implementation.md) and [`margin-phase-3-implementation.md`](margin-phase-3-implementation.md).

**A note on the number.** The file called `margin-phase-3-implementation.md` is the third plan and covers marks, the rest of the design's phase 2. This plan is named after its content to avoid a second "phase 3": it is the design's own phase 3.

**Status.** Proposed. Nothing is built yet. Every decision the design does not already settle is marked **(to confirm)** in section 1.2, with a recommendation; the code follows once they are answered.

**What changes for users.**

1. The buyer of a `Call` or a `Put` pays the premium to the seller when the trade executes, in the internal USD of the series' balance domain.
2. A long option reserves no margin: it is paid for. A short option reserves the full collateral of what it can owe.
3. At expiry the long receives the payoff and the short pays it. The two legs of every contract sum to zero.

**What does not change.** `Binary`, `Categorical` and `Linear` series, in trading, margin and settlement. The oracle fixing as the settlement price. Equity (cash plus collateral, no unrealized profit), withdrawals, deleveraging-only mode, the marks and everything that publishes them.

## 1. Decisions

### 1.1 Settled by the design

1. **The buyer pays the premium to the seller at trade time** (sections 4 and 10.2: "Today neither side pays and both lock collateral; this changes").
2. **A long option needs no cash beyond the premium** (section 4), so it reserves nothing.
3. **Sellers are margined** (section 4), and until phase 6 the margin is the current one, full collateral: phase 5 liquidates "on the current margin", phase 6 switches to risk-based initial margin, and "margin is never reduced before the machinery to liquidate exists" (section 15).
4. **Positions settle against the oracle fixing** (section 10.6): `max(S - K, 0)` per contract for a call, `max(K - S, 0)` for a put, in USD. The index at expiry is not used: the fixing is what the series' resolution clause names, and an index exists only for some underlyings.
5. **An account with negative equity at settlement** goes to the waterfall in phase 5 (section 10.6). Until then the solvency check of `prepare_settlement_impl` stays as it is; with full collateral on the short leg it cannot fail because of an option.

### 1.2 To confirm

1. **Where the premium moves (to confirm).** In `AccountState::cash_balances_usd` of the series' balance domain: the buyer's balance goes down by the premium and the seller's up by the same figure, in the same message that changes the two positions. The figure is one number, `qty x price` in USD base units with the price rounded up to `USD_DECIMALS`, exactly what a resting buy order reserved for it. The buyer passes the existing check on post-trade equity (`ensure_post_trade_margin`): equity after the premium must cover the reserved margin after the trade. Equity counts collateral with its haircut, so a buyer holding only collateral ends with a negative cash balance backed by that collateral, as a realised loss does today. _Recommended as written. Alternative: require the premium in cash, which would refuse buyers who hold only collateral and has no precedent in the code._
2. **What a short option reserves until phase 6 (to confirm).** Full collateral of a bounded payoff, the same rule `Binary`, `Categorical` and `Linear` follow today.
   - **Put**: the strike per contract. A put can never owe more.
   - **Call**: a call has no finite maximum, which section 1 of the design names as the reason full collateral cannot cover it. Three ways until phase 6:
     - (a) _Recommended._ A `Call` series may carry a `settlement_cap` above its strike, as `Linear` does. The payoff is `min(max(S - K, 0), cap - K)` and the short reserves `cap - K` per contract. A `Call` series with no cap accepts no trade that grows a short position. Both go away in phase 6, with the cap of `Linear` in phase 8.
     - (b) No cap anywhere: no trade may grow a short call until phase 6. Since every long needs a short, calls do not trade for three phases.
     - (c) A formula margin (for instance Deribit's standard margin, a share of the underlying plus the mark). It is lower than the worst case, so it needs re-margining and liquidation, which are phase 5: refused by the rule of section 15 quoted above.
   - The premium the seller receives is cash and counts in equity, so a seller needs `margin - premium` of its own.
3. **A long option is not counted in equity yet (to confirm).** Section 4 says a long option "counts at mark in equity". The marks plan (decision 12) and [`docs/ai/domain.md`](../ai/domain.md) keep every mark out of equity until the phase that liquidates on it, and section 5.3 (a model mark never becomes withdrawable cash) is not built. In this phase a long option is worth nothing to its account until it is sold or settles: conservative, and nothing reads a mark. _Recommended. Alternative: count long options at mark now, which brings section 5.3 forward and makes equity depend on the index, the rates and the volatility estimate before liquidation exists._
4. **Settlement fees on options (to confirm).** Today the insurance and protocol fees are a share of the gross payout of each leg. For a short option that payout is its own collateral coming back (`K - payoff` for a put), so the fee would be a share of the strike. _Recommended: the fees of an option are a share of the payoff the long receives; the short pays none. Alternative: as the other payoffs, on the gross payout of both legs._
5. **Positions and orders open at the upgrade (to confirm).** A position opened before this change holds a reserve sized by the earlier rule and no premium was ever paid for it. Three ways:
   - (a) _Recommended._ Once, at the upgrade: every resting order on a `Call` or `Put` series is cancelled and its margin released (`cancel_resting_orders`), and every open option position is closed with no cashflow and its reserve released. Nobody paid a premium, so nobody is owed one. A stored marker makes the step run once (rule 15). The option chain on staging is in the `Playground` domain.
   - (b) Convert: each series takes its last traded price as the premium, longs pay it, shorts receive it, and reserves are recomputed. It sums to zero, but a short may then hold a reserve its equity does not cover, which breaks the solvency invariant for that account.
   - (c) No code: confirm by query that no option position or order exists on staging and production before deploying. The upgrade would then rely on a check made by hand.

## 2. Scope

### 2.1 The payoff bound, in one place

`payoffs/` gains the bound of one option contract in USD base units: the strike for a put, `cap - strike` for a call with a cap, none for a call without. The margin of a short, the gross payout at settlement and the clamp of the unit payoff all read this one function, so the three cannot drift apart by a rounding.

### 2.2 Margin

`get_required_margin` for `Call` and `Put`: zero for a long or flat position, `|qty| x bound` for a short, whatever the price. A short call with no bound is an error the trade path turns into a typed rejection (decision 1.2.2).

### 2.3 The trade

`apply_trade` already computes, for each party, a cash delta and a reserved-margin delta, checks both parties, then mutates. For an option:

- the cash delta is the premium: paid by the buyer, received by the seller, one figure (decision 1.2.1);
- the mark-to-market term (`old margin - old margin at the trade price`) is zero by construction, since the margin of an option no longer depends on the price. Profit and loss on an option is realised by the premiums themselves: bought at 5 and sold at 7 leaves 2 in cash;
- the reserved-margin delta follows the net position: a buyer closing a short releases its reserve, a seller going short (or from long to short) reserves for the short part only.

`Binary`, `Categorical` and `Linear` trades go through the same function with a premium of zero and are unchanged; `Social` series move no cash and reserve nothing, as today.

### 2.4 Orders

A resting buy order reserves the premium it will pay (`qty x price`, rounded up), and a resting sell order the short margin of its whole quantity, whatever position its maker holds: orders of every payoff reserve as if they opened, and release on fill what the net position does not need. A partial fill releases the filled share (`submit_market_order_impl`), as today. No price bound is added for options: a premium is cash paid in full at the trade, so no price can leave a leg short of what it owes.

### 2.5 Settlement

`get_settlement_value` for options: the long's gross payout is `qty x unit payoff`, the short's `|qty| x (bound - unit payoff)`, with the unit payoff clamped to the bound. Through the existing `cashflow = payout - reserved margin - fees` the long receives the payoff, the short pays it out of its reserve and gets the rest back, and the two sum to zero before fees. The catch-all arm of the function goes: each payoff type has its own arm. Fees per decision 1.2.4.

### 2.6 Position transfers

`accept_position_transfer` keeps calling `get_required_margin` and so reserves by the new rule. No premium moves on a transfer: it moves a position between clearings, it is not a trade.

### 2.7 Registry (only with decision 1.2.2 (a))

`add_series` and `fork_series` accept a `settlement_cap` on a `Call` series when it is above the strike, and keep rejecting it on `Put`, `Binary` and `Categorical`. `Series` itself does not change: the field exists.

## 3. Parameters

None. Full collateral has no parameter; the cap of a call is a field of its series.

## 4. Pull requests

| PR  | Purpose                                                                                                        | Depends on  |
| --- | -------------------------------------------------------------------------------------------------------------- | ----------- |
| O1  | This plan                                                                                                      | nothing     |
| O2  | Registry: a `settlement_cap` on `Call` series (section 2.7). Only with decision 1.2.2 (a)                      | the answers |
| O3  | Clearing: the premium at trade time, the margin and settlement of options, the upgrade step, tests, `docs/ai/` | O2          |

The trade and the settlement change in one PR (O3): a premium paid at the trade with the earlier settlement, or the reverse, would leave positions the two halves read differently.

## 5. Files

O2:

| File                                                         | Content                                                  |
| ------------------------------------------------------------ | -------------------------------------------------------- |
| `src/registry/src/api/series.rs`, `api/series/tests.rs`      | The cap of a `Call`: accepted above the strike, tests    |
| `src/shared/src/types/series.rs`                             | The `SeriesError` variant for a cap not above the strike |
| `src/registry/registry.did`, `src/clearing/clearing.did`     | Regenerated                                              |
| `docs/ai/workflows/add-series-field.md`, `docs/ai/domain.md` | Where the cap applies                                    |

O3:

| File                                                              | Content                                                                             |
| ----------------------------------------------------------------- | ----------------------------------------------------------------------------------- |
| `src/clearing/src/payoffs/mod.rs` (or a new `payoffs/options.rs`) | The bound, the premium, option margin and settlement value (sections 2.1, 2.2, 2.5) |
| `src/clearing/src/trade/service.rs`                               | The premium in `apply_trade`; the typed rejection of a short call with no bound     |
| `src/clearing/src/api/trade/errors.rs` or `types/trade.rs`        | That rejection's error                                                              |
| `src/clearing/src/api/settlement/api.rs`                          | The fee base of options (decision 1.2.4)                                            |
| `src/clearing/src/migrations/`, `src/clearing/src/memory.rs`      | The upgrade step and its marker (section 7)                                         |
| `src/clearing/src/api/trade/tests/options.rs`                     | The unit tests of section 8                                                         |
| `src/clearing/tests/it/options.rs`, `tests/it/utils/`             | The integration tests of section 8; `add_option_series` on `TradeHelperTrait`       |
| `docs/ai/{domain,reusability,testing}.md`                         | Options in the domain rules, the new shared functions and fixtures                  |
| `docs/architecture/flows.md`                                      | The premium in the trade flow, if the page draws it                                 |

Existing unit tests that use a `Call` series only as a stand-in for "any series" (`trade/service.rs`, `api/trade/api.rs`, `api/settlement/api.rs`) are moved to a payoff that still behaves as they assume, or their expected figures are restated for the premium, each with the reason in the PR.

## 6. Endpoints

No new endpoint. Changed behaviour of `submit_limit_order`, `submit_market_order`, `submit_matched_trade` and `settle_series` on `Call` and `Put` series. One new `TradeError` variant (a short call with no bound) and, in O2, one new `SeriesError` variant: a new variant in a returned type is an incompatible Candid change, so both PRs carry the breaking-change marker.

## 7. Storage and upgrade

- No persisted type changes shape: `Position`, `LimitOrder`, `SettlementPosition` and `Series` stay as they are. A long option holds `reserved_margin_usd = 0`.
- The upgrade step of decision 1.2.5 (a) runs in `restore_state`, from the quarantined `migrations/` module, behind a marker stored as a new `opt` field of the stable state: absent in a blob written before this change (the step runs), present afterwards (it does not). It reads `SERIES` for the payoff type of each position and order; a position whose series the clearing no longer knows is left alone.
- A settlement plan already built for an option series when the upgrade lands is applied as built: its cashflows were computed by the rule in force when the fixing arrived.

## 8. Tests

Unit, on the pure functions:

- The bound: put, call with a cap, call without; strikes and caps with decimals other than `USD_DECIMALS`.
- Margin: long, short and flat, call and put, at several prices (the price must not matter).
- Settlement value and cashflow for **both sides of every position**: long and short, call and put, in, at and out of the money, at the cap and beyond it; each pair of legs sums to zero; the short never receives more than it reserved nor pays more.

Unit, on `execute_trade_impl` with state (`api/trade/tests/options.rs`), each asserting cash, reserved margin and position of **both** parties, and that the two cash changes sum to zero:

- open, increase, reduce, close, and flip (long to short, short to long), for calls and puts, at a higher and at a lower price than the entry;
- a buyer without the premium, a seller without the margin: rejected, and neither account changed;
- a short call on a series with no cap: rejected;
- a replayed trade id moves nothing twice (rule 15);
- limit order placed, partly filled, filled and cancelled on each side: reserve taken, released by the share filled, nothing left at the end;
- a property-style loop: a sequence of trades among several accounts followed by settlement at a range of fixings; total cash is conserved up to fees and every reserve ends at zero.

Unit, upgrade: a state with option positions and orders written by the earlier rule is restored once (positions closed, reserves and blocked margin released, other payoffs untouched), and a second restore changes nothing.

Integration (PocketIC): deposit, a limit order and a market order on a put and on a capped call, settlement in and out of the money, the balances of both accounts and a withdrawal by each; a rejected trade leaves both accounts as they were; `Binary` and `Linear` flows unchanged (the existing suites).

## 9. Deviations from the design

- **A call may carry a cap until phase 6** (decision 1.2.2 (a)). The design removes caps; this keeps the full collateral it also requires until liquidation exists.
- **A long option does not count in equity yet** (decision 1.2.3), where section 4 counts it at mark.
- **Option settlement fees are charged on the long's payoff only** (decision 1.2.4); the design does not say.
- **Open option positions are closed at the upgrade** (decision 1.2.5 (a)); the design does not cover the transition.
- **No daily variation margin** (section 10.3): an option's profit and loss moves into cash through premiums and at settlement. The daily settlement comes with the heartbeat of phase 5.
