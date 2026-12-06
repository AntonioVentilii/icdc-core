# Implementation plan: margin model, phase 3

Marks: section 5.2 of [`docs/risk/margin-model.md`](../risk/margin-model.md). It builds on phase 1 ([`margin-phase-1-implementation.md`](margin-phase-1-implementation.md): `Fixed`, the volatility estimate, the calendar, the timelock) and on phase 2 ([`margin-phase-2-implementation.md`](margin-phase-2-implementation.md): the price index of each underlying), which left marks out.

**A note on the number.** This is the third implementation plan, so it is called phase 3. In section 15 of the design, marks are the rest of phase 2 ("carry-adjusted marks, implied-volatility marks with model fallback"); the design's own phase 3, options on the margin model, is not started here.

**Status.** Approved on 6 December 2026, with every decision of section 1 and the reading of the basis average in section 10 as written here. Section 2 (the fixed-point maths) is built by PR D1, which carries this plan; sections 3 to 9 are built by PR D2. The six choices D2 added while building them were approved by the maintainer on 6 December 2026, and each is marked where it stands: the first mark parameters of an underlying compared with the defaults (section 3.5), `get_marks { series }` and `SignedDecimalValue` (section 7), the ten-year bound of volatility time (section 3.4), a crossed book counting as liquid within twice the band (decision 7), and one `USD` constant (section 4).

**What changes for users.** Nothing in D1: no state, no endpoint, no Candid. D2 adds public queries that publish a mark per series, and risk-administrator endpoints for the parameters behind them.

**What does not change.** Margin is still computed by `get_required_margin` with full collateral, equity does not count unrealized profit, and settlement keeps its oracle fixing. A mark is published and not consumed, as `k_eff` has been since phase 1: liquidation on the mark is phase 5 and risk-based margin is phase 6.

## 1. Decisions

1. **Marks are computed when asked, from state.** A mark is a pure function of the index, the rates, the volatility estimate, the calendar, the book and the clock. Nothing stores it, so a query always answers for now and there is nothing to keep in step. The one stored figure is the average of the observed basis (decision 8), which has memory by definition.
2. **Which series have a mark.** `Linear`, `Call` and `Put` series whose underlying maps to an established index (`index_underlying_of`: `BASE` or `BASE/USD`). `Binary` and `Categorical` have none: section 4 of the design keeps them fully collateralized, and section 5.2 names no mark for them. A series with no index, or whose index never had a value, answers with an error, never with a figure.
3. **A stale index still gives a mark**, on its last value, flagged `index_stale`. Section 5.4 of the design liquidates on the last valid mark; widening it by the volatility elapsed is phase 5, with liquidation.
4. **Money-market rates are one annual simple rate per currency**, in a map keyed by currency code (`USD`, `BTC`, `EUR`). Every series is quoted against USD today, so `r_quote` is the rate of `USD` and `r_base` the rate of the base. A crypto base has a rate too (its funding or staking yield), set explicitly, zero included. **A mark needs both rates set**: a missing rate is an error for that series, not a silent zero that would publish spot as if it were a forward.
5. **Rates have no safe direction** (approved on 6 December 2026). A higher rate raises some marks and lowers others, so no change can be called a tightening. The first setting of a currency's rate applies at once (nothing depended on it); every later change waits behind the timelock, whatever its sign. The cost is a mark that lags a central-bank move by the timelock: 50 basis points over a three-month forward is about 0.12% of the price, inside `mark_band`. The alternative, a small step allowed at once, needs a limit on how often it can be taken and is left out until it is needed.
6. **Time for carry is calendar time, time for options is volatility time.** `T` in the forward is `(expiry - now) / 365 days`. The option's time is the volatility time from now to expiry: each UTC day's weight (section 6.3 of the design) times the share of that day still ahead, plus the full extra weight of every calendar event between now and expiry. The ramp of `volatility_time` is not applied: it exists so margin does not jump when an event enters the MPOR, and an option's value has no such horizon.
7. **A series is liquid when its book quotes both sides in size, close together** (approved on 6 December 2026). The quote on each side is the impact price: the price of the resting order at which the cumulative size from the best price reaches `impact_notional` (in USD, at the model forward). A single small order therefore cannot set the mark. A `Linear` series is liquid when both impact prices exist and are no further apart than twice `mark_band`: a book wider than the whole band says nothing the model does not. A crossed book (the impact bid above the impact ask) is as wide as it is crossed, so it counts as liquid within the same distance (approved by the maintainer on 6 December 2026). No new spread parameter is needed.
8. **`Linear`: two figures, as the design names two uses.**
   - `mark`: the mid of the two impact prices when the series is liquid, bounded within `mark_band` of the model forward `F`; `F` otherwise. Each mark says which (`Book` or `Model`).
   - `liquidation_mark`: `F x (1 + basis_average)`. The observed basis is `mid / F - 1`, bounded to `mark_band` before it is averaged. Once per index round the average moves towards it by `1 - exp(-dt / basis_time_constant)`, where `dt` is the time since it last moved; in a round where the series is not liquid it decays towards zero by the same factor, so a mark with no book returns to the model. It starts at zero, so the first quote cannot move it at once.
9. **`Call`, `Put`: Black-76 on the model forward `F`**, with the total standard deviation `sigma_used x sqrt(volatility time to expiry)`. `sigma_used` is the floored daily volatility of phase 1. While the estimate is provisional (fewer than 250 returns) there is no floor and so no model volatility: the series answers with an error.
10. **Implied volatility is used only when both quotes agree with the model.** The solver is run on the impact bid and on the impact ask. If both exist, both have a solution, and both lie within `iv_band` of the model's (`|implied / model - 1| <= iv_band`), the mark uses their average; otherwise the model volatility. This is the design's sentence read literally ("quotes exist and lie within `iv_band`"), and it needs no spread parameter either: two quotes inside the band are at most `2 x iv_band` apart.
11. **Options are discounted at the USD rate** (approved on 6 December 2026). Black's formula carries a discount factor and the design's sentence does not mention one. The premium is paid in USD at trade time and the payoff in USD at expiry, so the factor is `1 / (1 + r_USD x T)`, simple interest like the forward. Leaving it out would overstate every option by about `r_USD x T`: with a 4% rate, 1% of its value at three months and 4% at a year.
12. **Section 5.3 (model marks do not create withdrawable cash) is not built now.** Equity today is cash plus collateral: it counts no unrealized profit at any mark (`AccountState::calculate_equity_usd`), so there is nothing a model mark could make withdrawable, and a restriction with no object would be dead code. It belongs to the phase that puts marks into equity (5 and 6). What this phase gives it is the `source` of every mark.
13. **Total standard deviation, not volatility and time, is what the option maths takes.** `black76` never sees a day or a year, so the unit of `sigma` (daily, in volatility time) stays the business of the caller and cannot be mixed up inside the formula.
14. **No floating point**, as everywhere in `risk/`: section 2 gives the method and the measured error of each function.

## 2. Scope of D1: fixed-point maths

Everything is `Fixed` (12 decimals, checked, truncating) and pure. Reference values in the tests were computed independently with 60 significant digits.

### 2.1 `exp`, the normal density and distribution

| Function      | Method                                                                                                                                                                                                                                                          | Error                                                                                                                     |
| ------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------- |
| `Fixed::exp`  | `x = k x ln(2) + r` with `ln(2)` held at 21 decimals, so `r` is exact; Taylor series of `e^r` until its terms vanish (at most 32 terms, about 14 in practice); scaled by `2^k`, rounding to nearest when `k < 0`. Zero below -32; `Overflow` from about 60.4 up | Below `10^-11`, absolute for `x <= 0` and relative for `x > 0`; `6.3 x 10^-12` measured over 11,700 points from -33 to 60 |
| `norm_pdf`    | `exp(-x^2 / 2) / sqrt(2 x pi)`; zero from 8 on in either direction                                                                                                                                                                                              | Below `10^-11`; `2.6 x 10^-12` measured                                                                                   |
| `norm_cdf`    | The upper tail of `\|x\|`, reflected. Up to 2: `1/2 - n(x) x sum of x^(2n+1) / (2n+1)!!`, all terms positive. Beyond 2: `n(x)` over Laplace's continued fraction, 60 levels (converged at 40). From 8 on: exactly 0 or 1                                        | Below `5 x 10^-11`; `1.3 x 10^-11` measured over 8,400 points from -8.1 to 8.1. `N(x) + N(-x) = 1` exactly                |
| `ln`, `sqrt`  | Already in `fixed.rs`, reused                                                                                                                                                                                                                                   | As phase 1 states                                                                                                         |
| `checked_abs` | New on `Fixed`                                                                                                                                                                                                                                                  | Exact                                                                                                                     |

The switch at 2 is where the two methods meet: the series multiplies the error of the density by its own sum, which grows with `x`, and the continued fraction needs more levels the closer it gets to zero.

### 2.2 Black-76

`Black76::new(kind, forward, strike, discount)` checks its inputs (forward, strike and discount strictly positive; the discount exceeds 1 when the USD rate is negative) and computes `ln(forward / strike)` once. Then:

- `price(stdev)`: `discount x (F x N(d1) - K x N(d2))` for a call, `discount x (K x N(-d2) - F x N(-d1))` for a put, `d1 = ln(F / K) / stdev + stdev / 2`, `d2 = d1 - stdev`. At zero `stdev` it is the discounted intrinsic value, and it is never below it. Error below `5 x 10^-11` of the larger of forward and strike, plus two raw units (`3.1 x 10^-11` measured on a grid of 2,496 options: forwards from 0.0065 to 100,000, strikes from a fifth of the forward to five times it, `stdev` from 0.001 to 7.9).
- `vega(stdev)`: `discount x F x n(d1)`, the derivative with respect to `stdev`.
- `intrinsic()`.

A put is priced from its own formula, not from the call by parity, so parity is a test: it holds to two raw units over the grid.

### 2.3 Implied volatility

`implied_stdev(price)` returns the total standard deviation that reproduces `price`.

- **Bounds.** It searches `[0, 8]`. A price below the discounted intrinsic value fails with `PriceBelowIntrinsic`, a price above the value at 8 with `PriceAboveBound`, a price equal to the intrinsic value is zero.
- **Method.** Newton's method kept inside a bracket (`rtsafe` of Numerical Recipes), from the inflection point `sqrt(2 x |ln(F / K)|)` of Manaster and Koehler. The midpoint of the bracket replaces a Newton step that would leave the bracket, that is not at most half the step before last, or where vega is zero.
- **Tolerance.** It stops when the price it reproduces is within `10^-10` of the discounted forward, or when a step is at most `10^-10`.
- **Termination.** At most 100 iterations, then `NotConverged`. Halving alone reaches the step tolerance in 37; the worst case measured on the grid is 16.
- **What it guarantees.** Price to volatility to price: within the tolerance plus the error of one price, everywhere. Volatility to price to volatility: within the price tolerance divided by vega per unit of forward, so to `10^-8` where vega is at least a tenth of the forward. Far from the money the price hardly depends on the volatility and many values reproduce it; the mark of decision 10 uses an implied volatility only inside `iv_band`, which is where that does not matter.

## 3. Scope of D2: marks

### 3.1 The forward

`F = S x (1 + (r_USD - r_base) x T)`, `S` the index value, `T` in years of 365 days, zero at and after expiry. Errors: no index for the series' underlying, an index never accepted, a rate not set.

### 3.2 The book

One pass over `LIMIT_ORDERS` gives, for every series, the bids from the highest price down and the asks from the lowest up; the impact price of a side is the price of the order at which the cumulative `qty x F` reaches `impact_notional`. A side whose resting size is smaller has no impact price. This reads the book the clearing already keeps; nothing new is stored. Orders are keyed by id, so the pass is linear in the number of resting orders of the canister, once per query and once per index round whatever the number of series: acceptable today, and replaced by a per-series index of the book if the measured budget of phase 6 asks for it.

### 3.3 `Linear`

Decision 8. The average of the basis is updated in the index round (`risk/xrc.rs`), after the rates of that round are recorded, for every `Linear` series the clearing knows whose index is established and which has not expired; entries of expired series are dropped in the same pass.

### 3.4 `Call`, `Put`

Decisions 9 to 11, on `risk/black76.rs`. The strike comes from `Series::strike`; a series without one answers with an error. The view carries the price, the volatility used (daily, per unit of volatility time), the volatility time to expiry, the forward, the discount and the source (`BookImplied` or `Model`). Volatility time is measured up to ten years ahead; an option expiring later answers with an arithmetic error instead of a loop over every day to its expiry (approved by the maintainer on 6 December 2026).

### 3.5 Governance

| Change                                                                                   | Speed                                                 |
| ---------------------------------------------------------------------------------------- | ----------------------------------------------------- |
| First rate of a currency                                                                 | Immediate                                             |
| Any later change of a rate                                                               | Timelocked (`ChangeMoneyMarketRate`, `from` and `to`) |
| Narrow `mark_band` or `iv_band`, raise `impact_notional`, lengthen `basis_time_constant` | Immediate                                             |
| Any loosening of the mark parameters                                                     | Timelocked (`ChangeMarkParams`, `from` and `to`)      |

A pending change records the value it changes from and is rejected at execution if that value moved; an immediate tightening withdraws a pending change on the same key (phase 1's rules). Every change is audited. An underlying that never had mark parameters set is on the defaults of section 4, and the same rule holds against them: its first setting applies at once only if it loosens none of them (approved by the maintainer on 6 December 2026).

## 4. Parameters

Per currency:

| Parameter | Default                    | Bounds      |
| --------- | -------------------------- | ----------- |
| `rate`    | none (a mark needs it set) | [-5%, 100%] |

Per underlying (`MarkParams`):

| Parameter             | Default    | Bounds                    | Looser is |
| --------------------- | ---------- | ------------------------- | --------- |
| `mark_band`           | 1%         | [0.1%, 10%]               | wider     |
| `iv_band`             | 25%        | [5%, 100%]                | wider     |
| `impact_notional`     | 10,000 USD | [100 USD, 10,000,000 USD] | smaller   |
| `basis_time_constant` | 1 hour     | [5 minutes, 24 hours]     | shorter   |

`mark_band` and `iv_band` are the design's (section 13). `impact_notional` and `basis_time_constant` are new: the design says "liquid" and "exponential average" without a number (approved on 6 December 2026, with their defaults).

Constants in `risk/params.rs`: the 365-day year of the carry, and `USD`, the quote of every index, which `index.rs` and `xrc.rs` each spelled out before (approved by the maintainer on 6 December 2026). Constants of the maths (the switch at 2, the 60 levels, the tolerances, the cap of 100 iterations, the search bound of 8) live next to the function that owns them, in D1.

## 5. Pull requests

| PR  | Purpose                                                                                                                                                           | Depends on |
| --- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------- |
| D1  | This plan and the fixed-point maths of section 2: `exp`, the normal density and distribution, Black-76, the implied-volatility solver                             | nothing    |
| D2  | Marks: rates and mark parameters with their governance, the forward, the book, `Linear` and option marks, the average of the basis, the queries (sections 3 to 8) | D1         |

Two PRs because they are two purposes with different risk: D1 is pure functions that can be reviewed against reference values alone; D2 adds persisted state, privileged parameters and a public figure that liquidation will read.

## 6. Files

D1:

| File                                          | Content                                                                            |
| --------------------------------------------- | ---------------------------------------------------------------------------------- |
| `src/clearing/src/risk/fixed.rs`              | `Fixed::exp`, `Fixed::checked_abs`                                                 |
| `src/clearing/src/risk/normal.rs`             | `norm_pdf`, `norm_cdf`                                                             |
| `src/clearing/src/risk/black76.rs`            | `Black76`, `OptionKind`, `Black76Error`, the solver                                |
| `docs/ai/{structure,patterns,reusability}.md` | The new files and functions, and how a numerical function is documented and tested |

D2:

| File                                                          | Content                                                                                   |
| ------------------------------------------------------------- | ----------------------------------------------------------------------------------------- |
| `src/clearing/src/risk/marks.rs`                              | `MarkState`, `MarkParams`, the forward, the impact prices, the marks (pure)               |
| `src/clearing/src/risk/volatility.rs`                         | Volatility time from now to a time, sharing the day weights of `volatility_time`          |
| `src/clearing/src/risk/params.rs`                             | Bounds and defaults of section 4                                                          |
| `src/clearing/src/risk/fixed.rs`                              | `Fixed::from_scaled`, the conversion of a signed decimal, which `from_decimal` now shares |
| `src/clearing/src/risk/timelock.rs`, `risk/state.rs`          | `ChangeMoneyMarketRate`, `ChangeMarkParams`, their execution                              |
| `src/clearing/src/risk/xrc.rs`                                | The update of the basis averages at the end of an index round                             |
| `src/clearing/src/api/risk/{api,params,results,errors}.rs`    | The endpoints of section 7                                                                |
| `src/clearing/src/lib.rs`, `src/clearing/clearing.did`        | The new types in scope of `export_candid!`, the regenerated Candid                        |
| `src/clearing/tests/it/marks.rs`, `tests/it/{prices,risk}.rs` | Integration tests; the index and backfill helpers they share                              |
| `docs/ai/{patterns,reusability,domain}.md`                    | The mark as the price of a series, its sources, the new shared functions                  |

## 7. Endpoints (D2)

Updates:

| Endpoint                                                                                          | Caller     | Effect      |
| ------------------------------------------------------------------------------------------------- | ---------- | ----------- |
| `set_money_market_rate { currency, rate }`                                                        | risk admin | Section 3.5 |
| `set_mark_params { underlying, mark_band, iv_band, impact_notional_usd, basis_time_constant_ns }` | risk admin | Section 3.5 |

Queries, public:

- `get_marks { series }`, at most 100 ids (the field is not `series_ids`, because a record of that one field already exists under two other names and Candid, which names types by their shape, would have renamed those;approved by the maintainer on 6 December 2026): one entry per id, in order, each either a mark or the reason there is none (unknown series, payoff without a mark, no index, a rate not set, provisional volatility, an arithmetic error). One series failing does not fail the others, and no failure is replaced by a figure. A single series is a list of one, so there is no second endpoint for it.
- `get_mark_params`: the rate of every currency that has one, and the mark parameters in force for every underlying (its own, or the defaults).

A mark entry: the series, the time, the index value and whether it is stale, the forward, `mark` and its source; for `Linear` the `liquidation_mark` and the basis average; for options the fields of section 3.4. Both impact prices are returned when they exist, so a reader can see why a book was or was not used.

A rate and the basis average can be negative, and `DecimalValue` cannot: they travel as `SignedDecimalValue` (`value`, an integer with its sign, and `decimals`), a new type of the risk API (approved by the maintainer on 6 December 2026). The argument of `set_money_market_rate` and an entry of the rates `get_mark_params` lists are one type, `MoneyMarketRate`, for the same reason `get_marks` avoids `series_ids`.

The new variants of `PendingActionKindView` change a type that existing queries return, so D2 carries the breaking-change marker.

## 8. Storage and upgrade (D2)

- `RiskState.marks: Option<MarkState>`, an `opt` field: a phase-2 blob decodes with `None`, which restores an empty `MarkState` (no rate, no mark parameters, no average). Tested with a phase-2 `RiskState` shadow, as phase 2 did with phase 1's.
- `MarkState`: the rates by currency, `MarkParams` by underlying, the basis average and the time it last moved by series.
- `TimelockedAction` gains two variants; old blobs decode because a variant type accepts any subset of its cases.
- No new timer: the basis averages move inside the index round that phase 2 already schedules.
- Not touched: `StableState`, `Series`, `LIMIT_ORDERS`, `ASSET_METRICS`.
- D1 stores nothing.

## 9. Tests

D1, unit (in each file's `tests` module):

- `exp`: known values from `e^-27.5` to `e^40`, exact at zero, zero far below, `Overflow` far above, `exp(ln(x))`.
- `norm_cdf`: 16 reference values from -7.5 to the 95% quantile, including both sides of the switch at 2; exact at zero and from 8 on; `N(x) + N(-x) = 1` at every hundredth from -8.5 to 8.5, and no decrease from one hundredth to the next. `norm_pdf`: reference values and the cutoff.
- Black-76: Hull's put on a crude oil future (1.12 in the book, 1.116641456559 to 12 decimals); ten reference prices across forwards from 0.0065 to 100,000, calls and puts, in, at and out of the money; put-call parity over the grid; the intrinsic value at zero `stdev` and a price that grows with `stdev`; vega against a reference value and against the slope between two prices; input validation.
- Solver: price to volatility to price over the grid, with the iteration count bounded; volatility to price to volatility where vega is material; a price below intrinsic, a price above the bound, a price equal to intrinsic, the price at the bound.

D2, unit: the forward with positive, negative and zero carry and at expiry; each missing input as its own error; impact prices (a small order ignored, a side too thin, both sides); the `Linear` mark from the model, from the book, at each edge of the band, with a book wider than the band; the basis average (starts at zero, moves by the documented factor, bounded by the band, decays without a book, dropped at expiry); volatility time to expiry across a weekend and an event; an option marked on the model, on the book when both quotes are inside `iv_band`, on the model when one is outside, when one has no solution, when the book is one-sided; governance (first setting, tightening immediate, loosening and every later rate change pending with `from`, a moved value rejected at execution); a phase-2 `RiskState` decodes with `marks = None`.

D2, integration (PocketIC, `xrc_mock`): rates and parameters set through the timelock; an index fed by the timer and a `Linear` mark that follows it with carry; orders placed and the mark moving to the book inside the band; the basis average moving over index rounds; an option mark on the model; `get_marks` with a mix of valid and invalid ids; non-administrators rejected; an upgrade keeps rates, parameters and averages.

## 10. Deviations from the design

- **"Phase 3" here is the rest of the design's phase 2** (the note at the top).
- **An index print still moves the mark.** Section 5.2 says the average of the basis means "one manipulated index print cannot by itself trigger liquidations". `F x (1 + basis_average)` is the construction venues publish (index plus an average of the basis), and it damps a print of the **book**, not of the index: an index print inside the jump limit moves `F`, and so the mark, at once. What stands against a bad index print is section 5.1 (the quorum of sources and the jump limit with confirmation, built in phase 2). Whether liquidation should also wait for a second index round is a decision for phase 5 (this reading was approved on 6 December 2026).
- **Two figures for `Linear`** (`mark` and `liquidation_mark`) where the design speaks of "the mark" (decision 8).
- **"Liquid" is defined by impact prices and the band** (decision 7), with one new parameter, `impact_notional`; the average of the basis has another, `basis_time_constant`.
- **A discount factor on options** (decision 11).
- **Rates change only through the timelock after their first setting**, in both directions (decision 5).
- **The first mark parameters of an underlying are immediate only when they loosen none of the defaults** (section 3.5). The approved plan made any first setting immediate; since the defaults are in force until then, that would have let one loosening per underlying skip the timelock. The maintainer approved this rule on 6 December 2026.
- **No option mark while the volatility is provisional** (decision 9), and no mark at all without both rates (decision 4).
- **Marks are published, not consumed**, and section 5.3 waits for the phase that consumes them (decision 12).
- **The option's forward is the model forward**, also when a `Linear` series of the same expiry has a liquid book: one input fewer that a book can move.
- **Binary and Categorical have no mark**; they stay fully collateralized (section 4 of the design).
