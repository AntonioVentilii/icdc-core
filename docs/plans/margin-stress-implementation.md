# Implementation plan: the stress library

Design phase 4 of [`docs/risk/margin-model.md`](../risk/margin-model.md) (section 15): "Stress library. Fixed stressed periods and stress scenarios per underlying, for the default fund and the historical-simulation check (section 8)." It builds on the plans before it: [`margin-phase-1-implementation.md`](margin-phase-1-implementation.md) (roles, bounds, the timelock, price history), [`margin-phase-2-implementation.md`](margin-phase-2-implementation.md) (the index), [`margin-phase-3-implementation.md`](margin-phase-3-implementation.md) (the fixed-point option maths and marks) and [`margin-options-implementation.md`](margin-options-implementation.md) (options on the margin model).

**Status.** Proposed. The eleven decisions of section 1.2 are to be confirmed by the maintainer. Built by the PR that carries this plan.

**The principle behind the decisions.** The clearing is built to its final design, with no stopgap. When something a figure depends on does not exist yet, the figure is refused with an explicit error that names what it needs.

**What this adds.**

1. Each underlying has a list of **stress scenarios**: historical extremes, each a price move applied down and up and the rise of volatility that came with it.
2. Each underlying has a list of **stressed periods**: stretches of its price history that always belong to the historical-simulation window.
3. The risk administrator adds to both lists at once and takes entries out through the timelock. Anyone reads them.
4. The clearing computes the **stressed loss** of a portfolio in one balance domain: its `Linear`, `Call` and `Put` positions revalued from their marks under every scenario, by underlying. The owner of an account reads it for their own positions.

**What does not change.** Trading, margin, settlement, equity, withdrawals, marks. **Nothing consumes the library yet**, the same way marks are published and not consumed: no margin, no balance and no gate reads a stressed loss or a stressed period. The default fund of phase 5 sizes itself on the scenarios, and the historical-simulation check of phase 6 reads the periods.

## 1. Decisions

### 1.1 Settled by the design

1. **Stress and historical simulation are checks, not the margin** (section 8): a stressed loss does not enter the margin of an account.
2. **Stress scenarios are a list per underlying of historical extremes, applied as price shocks in both directions** (section 8.2).
3. **Stressed periods are part of the historical-simulation window whatever the lookback** (section 8.1).
4. **Positions on different underlyings never offset** (section 7, and phase 9 for the day they do).
5. **The risk administrator owns risk parameters; a change that lowers protection waits behind the timelock; methods and parameters are public; positions are read by their owner** (sections 11.3 and 12).
6. **Every figure is fixed point with checked arithmetic** (section 7.7), on the `Fixed` type and the Black-76 pricer of phase 3.
7. **`Binary` and `Categorical` series stay fully collateralized** (section 4), so they are outside the library.

### 1.2 To confirm

**Decision 1 (to confirm): what phase 4 holds.** The stress scenarios and stressed periods of section 8, their governance and publication, and the revaluation of a portfolio under the scenarios. Not the risk matrix of section 7 (its tables, the delta and roll shocks and the term scaling of its volatility shocks are phase 6), not the Cover 2 target or the open interest cap (phase 5), not the historical simulation itself (phase 6). Runner-up: also build the risk arrays of section 7.7 here, which would take phase 6's scope and its unsettled volatility formula.

**Decision 2 (to confirm): the price shock.** A scenario carries one positive move `m` as a fraction of the price, and is applied as `price x (1 - m)` and `price x (1 + m)`. `m` is bounded to 1% to 95%, so the down move always leaves a price. Runner-up: a move symmetric in logarithms, `price x exp(-m)` and `price x exp(m)`, which never reaches zero but does not read as "the move of that day".

**Decision 3 (to confirm): volatility in a stress scenario.** A scenario also carries the relative rise of volatility that came with the move (0 to 300%; BTC implied volatility rose by more than half on 12 March 2020). Each direction is revalued twice, with volatility unchanged and with volatility up, so one scenario gives four cases and the worst of them counts. The rise multiplies the total standard deviation of the option's mark, with no scaling by time to expiry: the scaling of section 7.1 belongs to the risk matrix and its formula is settled in phase 6. Runner-up: price shocks only, which would understate what a seller of options loses in a crash.

**Decision 4 (to confirm): the lists are loaded, not written in code.** Scenarios and periods are added by the risk administrator through the endpoints, each with a label and its date so anyone can check it against the price history. Phase 1 took the same course for the event calendar. The size of a move is data measured from a source, not a constant of the program. Runner-up: constants in code for the events the design names, which would put unverified figures in the repository and need a release to correct one.

**Decision 5 (to confirm): adding applies at once, removing waits.** One more scenario can only raise a stressed loss, and one more period only adds stressed observations, so both apply at once. Taking one out waits behind the timelock, as a pending action that records the whole entry. An entry never changes: to replace one, add the new one and remove the old. Only a risk administrator adds or proposes; execution and cancellation follow the existing rules of pending actions. Runner-up: every change behind the timelock, which would delay a scenario the risk administrator needs today.

**Decision 6 (to confirm): a position is revalued from its mark.** A stressed loss starts from the mark the clearing publishes (`Marker`, phase 3).

- `Linear`: `mark x (1 +/- m) - mark` a contract. The basis the book shows stays the same share of the forward.
- `Call`, `Put`: Black-76 on `forward x (1 +/- m)`, at the strike, the discount and the time of the mark, at the total standard deviation of the mark times `1` or `1 + volatility_shock`, less the mark. The shock is instantaneous: no time passes.

Runner-up: shock the index and rebuild each mark, book included, which would need an assumption on what the book does in a crash.

**Decision 7 (to confirm): how cases add up.** Inside an underlying, the profit and loss of every position is summed case by case, so offsetting positions are recognized, and the stressed loss is what the worst case loses, zero when every case gains. Across underlyings the losses are added: each underlying is taken at its own worst case. Runner-up: joint scenarios across underlyings, which is phase 9.

**Decision 8 (to confirm): no figure without its inputs.** An underlying with a live position and no scenario answers `NoScenarios`; one with a position that has no mark answers `NoMark` with the series and the reason; the other underlyings still answer and the total is absent. A position on a series the clearing does not know fails the whole answer, since its balance domain is unknown. Runner-up: leave out what cannot be revalued and report the rest, which would publish a loss that looks complete and is not.

**Decision 9 (to confirm): expired series add nothing and are listed.** A series past its expiry settles against the fixing (section 10.6): no move of the market after expiry changes what it pays. Its positions add nothing to any case, need neither a scenario nor a mark, and are listed in the answer. Runner-up: refuse the underlying until the series settles, which would leave an account without a stressed loss for as long as one fixing is late.

**Decision 10 (to confirm): what is published.** `get_stress_library` is public and lists the scenarios and periods of every underlying. `get_stress_losses` answers a caller for their own positions in one balance domain, computed when asked and stored nowhere. Nobody else reads an account's stressed loss until the grants of phase 7. Runner-up: no account query until phase 5 consumes the library, which would leave the computation unreachable and untested on the canister.

**Decision 11 (to confirm): stressed periods.** A period is a range of days, both ends included, not in the future, at most 366 days long. Periods of one underlying never overlap, so no day counts twice. A period may be added before its history is loaded; the query reports how many daily points of the active history each period holds, so a period without data is visible. `hs_lookback` and `stressed_weight` (section 13) weigh the periods inside the historical simulation and come with it in phase 6. Runner-up: refuse a period the history does not cover, which would force an order between the backfill and the library for no gain.

At most 16 scenarios and 16 periods per underlying: each scenario costs four revaluations of every series with a position.

## 2. Scope

### 2.1 The library

`src/clearing/src/risk/stress.rs` holds the types (`StressScenario`, `StressedPeriod`, `StressState`), the operations on `RiskState` (`add_stress_scenario`, `propose_stress_scenario_removal`, `add_stressed_period`, `propose_stressed_period_removal`, the readers) and the computation.

`StressState` is the optional `stress` field of `RiskState`, next to `prices` and `marks`. Scenarios and periods share one id counter.

Validation of a scenario: a known underlying, a label of 1 to 64 characters, a date not in the future, the move and the volatility rise within their bounds (`STRESS_PRICE_MOVE_BOUNDS`, `STRESS_VOLATILITY_SHOCK_BOUNDS` in `risk/params.rs`), no scenario of the underlying with the same date, move and rise, room under the cap.

### 2.2 The timelock

Two actions, `RemoveStressScenario` and `RemoveStressedPeriod`, each keyed by the id of its entry, so a second proposal replaces the first. Execution takes the recorded entry out of the list and fails with `ActionNoLongerValid` when it is no longer there.

### 2.3 The computation

`Stresser` wraps a `Marker`, so the volatility of an underlying is estimated once and every mark is the published one.

1. Holdings are filtered: nothing held, another balance domain, `Binary` and `Categorical` are left out; the `Social` domain moves no cash and gives an empty portfolio.
2. The rest is grouped by the underlying whose index prices the series (`index_underlying_of`); a quote with no index is grouped under its own name, where it answers with the reason.
3. Per underlying: expired series are set aside; with nothing live left the answer has no cases. Otherwise the scenarios are expanded into cases in a fixed order (scenarios in the order of the list; down then up; volatility unchanged then up), each live series is marked and valued once per case, and the result times the signed quantity is added to the case.
4. The loss of an underlying is `max(0, -min(pnl))`; the loss of the portfolio is the sum.

A position is a signed whole number of contracts and a mark is in USD a contract, so a profit or loss is in USD at 12 decimals. Every step is checked; an overflow is `ArithmeticError`.

### 2.4 What later phases add

- **Phase 5** reads the stressed loss of every account to compute the Cover 2 target and the open interest cap, after each account's own margin.
- **Phase 6** reads the stressed periods in the historical-simulation check, puts collateral that is also an underlying into the risk matrix as a long position (section 7.5), and decides whether the stress revaluation takes the same collateral position.
- **Phase 8** removes `settlement_cap` from `Linear` series. Until then the stressed value of a `Linear` position follows its mark, which the cap does not bound, as marks do since phase 3.

## 3. Parameters

| Parameter                        | Bounds        | Meaning                                               |
| -------------------------------- | ------------- | ----------------------------------------------------- |
| `price_move` of a scenario       | 1% to 95%     | Size of the move, applied down and up                 |
| `volatility_shock` of a scenario | 0 to 300%     | Relative rise of volatility in the volatility-up case |
| Scenarios per underlying         | at most 16    |                                                       |
| Stressed periods per underlying  | at most 16    |                                                       |
| Length of a stressed period      | 1 to 366 days |                                                       |

No default: an underlying starts with empty lists.

## 4. Pull requests

One: this plan, the library, its endpoints, the tests and the docs.

## 5. Files

| File                                                       | Change                                                                      |
| ---------------------------------------------------------- | --------------------------------------------------------------------------- |
| `src/clearing/src/risk/stress.rs`                          | New: types, state operations, `Stresser`, unit tests                        |
| `src/clearing/src/risk/mod.rs`                             | Registers the module                                                        |
| `src/clearing/src/risk/params.rs`                          | The two bounds                                                              |
| `src/clearing/src/risk/timelock.rs`                        | The two actions and their keys                                              |
| `src/clearing/src/risk/state.rs`                           | The `stress` field; execution of the two actions                            |
| `src/clearing/src/risk/marks.rs`                           | Its test fixtures become visible to the other tests of the crate            |
| `src/clearing/src/api/risk/{api,params,results,errors}.rs` | The endpoints, their types, `StressError`, `RiskError::StressEntryNotFound` |
| `src/clearing/src/lib.rs`                                  | The imports `export_candid!` needs                                          |
| `src/clearing/tests/it/stress.rs`, `main.rs`, `prices.rs`  | The integration test; two helpers of `prices.rs` shared with it             |
| `src/clearing/clearing.did`                                | Regenerated                                                                 |
| `docs/ai/{patterns,reusability,structure}.md`              | The library in the catalog and the patterns                                 |

## 6. Endpoints

| Endpoint                          | Kind   | Caller             | Answer                                                           |
| --------------------------------- | ------ | ------------------ | ---------------------------------------------------------------- |
| `add_stress_scenario`             | update | risk administrator | The id of the scenario; applies at once                          |
| `propose_stress_scenario_removal` | update | risk administrator | The id of the pending action                                     |
| `add_stressed_period`             | update | risk administrator | The id of the period; applies at once                            |
| `propose_stressed_period_removal` | update | risk administrator | The id of the pending action                                     |
| `get_stress_library`              | query  | anyone             | Scenarios and periods of every underlying, with history coverage |
| `get_stress_losses`               | query  | not anonymous      | The caller's stressed loss in one balance domain, by underlying  |

`list_pending_actions` gains the two kinds of pending action and `RiskError` gains `StressEntryNotFound`: clients that decode those types have to know the new variants, so the Candid change is marked as incompatible.

## 7. Storage and upgrade

`RiskState::stress` is `opt`, so a state saved before this release decodes with no library (`docs/ai/migrations.md`: an `opt` field needs no migration). `TimelockedAction` gains two variants, which a state saved before never holds. A test encodes the earlier shape and decodes it.

## 8. Tests

**Unit, `risk/stress.rs`** (hand-computed on the marks fixture: BTC at 100,000 USD, USD at 4%, so a one-year forward is marked at 104,000):

- the four cases of a scenario and their order;
- a long and a short `Linear` position: 3 contracts, 40%, 124,800 USD either way;
- offsets inside an underlying: long 3 at 104,000 against short 2 at 108,000 loses 38,400; a flat book loses nothing;
- two scenarios give eight cases and the harsher sets the loss;
- `Call` and `Put`, long and short: each case equals Black-76 computed independently on the shocked forward and standard deviation;
- far from the strike: a long call loses its mark and no more when the price falls 40%, and is worth the discounted forward less the strike when it rises 40%; a short put owes the discounted strike less the forward; to a thousandth of a dollar;
- the volatility-up case is worth more to the holder and is the worst case of the seller;
- edge cases: an empty portfolio; holdings of nothing, of a `Binary` series, of another domain and of the `Social` domain; an expired series alone and next to a live one; no scenario; no mark (no volatility, no strike); one underlying failing next to one answering; an unknown series; an overflow;
- governance: validation and bounds of scenarios and periods, the caps, duplicates and overlaps, removal through the timelock, replacement and cancellation of a pending removal, a removal whose entry already left, history coverage of a period;
- storage: a phase-3 state decodes without the library; a state with a library and a pending removal survives its own encoding.

**Unit, `api/risk/api.rs`:** `get_stress_losses_impl` answers for the caller's positions only, in the domain asked for.

**Unit, `risk/timelock.rs`:** the keys of the two actions.

**Integration, `tests/it/stress.rs`:** only a risk administrator adds or proposes (an outsider and a controller are refused); bounds through the endpoint; the library is public; a period reports its history once the backfill is active; a `Linear` position opened by a trade has a stressed loss of 16 USD for both sides (4 contracts at 10 USD, 40%); an anonymous caller is refused; a bystander loses nothing; a harsher scenario applies at once; everything survives an upgrade; removals wait behind the timelock, show what leaves, and after them the position answers `NoScenarios`.

Option positions are covered by unit tests only: no trade can open a short option until phases 5 and 6, so no call of the canister produces one.

## 9. Deviations from the design

- **A volatility rise on each stress scenario** (decision 3), where section 8.2 speaks of price shocks.
- **No list in code** (decision 4), where section 15 says "fixed": the lists are fixed by governance, since a removal waits behind the timelock, not by the program.
- **An account query** (decision 10), which section 8 does not ask for.
- **Collateral is not in the stressed portfolio** (section 2.4): section 7.5 puts it in the risk matrix, which is phase 6.
