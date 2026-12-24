# Margin model

- **Status**: Approved design, revised after independent review; margin method aligned with Deribit's portfolio margin on 5 December 2026
- **Scope**: `clearing` (risk engine, accounts), `registry` (instruments, venues), `shared` (types)
- **Supersedes**: the full-collateral model in `src/clearing/src/payoffs/mod.rs`, and the `settlement_cap` approach proposed in PR #86

## 1. Why this exists

The clearing engine was built to collateralize every position up front by its maximum possible loss, and `Binary`, `Categorical` and `Linear` series still work that way. That is not margin, it is locked collateral, and it breaks down exactly where derivatives matter:

- A short forward or a short call has no finite maximum loss, so it cannot be collateralized at all without inventing an artificial cap.
- Capital efficiency is poor: a participant posts the worst case instead of a realistic close-out loss.

This document defines a risk-based margin model in line with how listed-derivatives central counterparties and Deribit operate: participants post **initial margin** sized to the loss a position could suffer while it is being closed out, at a high confidence level; positions are **marked to market** continuously; accounts that fall below **maintenance margin** are **liquidated**; a **default fund** absorbs what liquidation cannot recover.

We do not invent a methodology. The margin of an account is Deribit's portfolio margin (section 7); validation, the default fund and governance follow the published practice of central counterparties. We own only the parameters.

## 2. Principles

1. **Risk based, not loss based.** Margin covers a high-confidence loss over the close-out horizon, not the theoretical maximum.
2. **One method for every instrument.** Positions are revalued under a fixed set of scenarios and margin is the worst result. No per-instrument formulas.
3. **One account, many venues.** A participant holds one clearing account. Trades executed on any connected venue net into it, and margin is computed once on the net portfolio. This is the reason a clearing house exists (section 11).
4. **Portfolio based.** Positions on the same underlying are revalued together, so offsetting positions (a covered call, a calendar spread, a long on one venue against a short on another) are recognized.
5. **Transparent methods, private positions.** Methods, parameters, historical series and aggregate figures are public and queryable. Positions are visible only to their owner, to agents the owner authorizes, and to the risk function (section 11.3).
6. **Conservative and anti-procyclical.** Margins must not collapse in calm markets and then spike in a crisis. Volatility has a floor, a stressed period is always part of the history, and stress scenarios always apply.
7. **No single key moves money.** Risk parameters have hard bounds, reductions of margin wait behind a timelock, and nobody can withdraw from the default fund (section 12).
8. **Published methods, our parameters.** Every choice below cites its source (section 17).

## 3. Concepts

| Term                    | Meaning                                                                                                                                             |
| ----------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------- |
| Index price `S`         | Spot reference for an underlying, built from several sources (section 9.5)                                                                          |
| Mark price              | Fair value of an instrument used for margin, PnL and liquidation (section 5)                                                                        |
| Equity                  | Cash + haircut collateral value + unrealized PnL of open positions at mark, minus margin reserved by fully collateralized instruments (section 7.5) |
| Initial margin (IM)     | Equity required to open or increase risk                                                                                                            |
| Maintenance margin (MM) | Equity below which the account is liquidated; `MM = mm_ratio x IM`                                                                                  |
| MPOR                    | Margin period of risk: the time assumed to close out a defaulting account                                                                           |
| Variation margin        | Mark-to-market PnL moved into cash                                                                                                                  |

Account rules:

- A trade that increases risk is accepted only if `equity_after_trade >= IM_after_trade`.
- A trade that only reduces risk is always accepted.
- If `equity < IM`, the account can only reduce risk.
- If `equity < MM`, the account enters liquidation (section 10.4).

Why three kinds of margin:

- **Initial margin** sizes the loss that could build up while a defaulting account is being closed out.
- **Maintenance margin** is lower so that an account opened exactly at IM is not liquidated by the first adverse tick. The gap between IM and MM is a buffer against routine moves.
- **Variation margin** settles profit and loss in cash every day, so losses never accumulate unseen until expiry and margin only has to cover the next few days of risk.

Central counterparties call their members for initial margin, and brokers issue a margin call to clients who fall below maintenance and ask them to restore initial margin by a deadline. ICDC follows Deribit and the other continuously trading venues instead: there is no call, the account is liquidated automatically, because the market never closes and nobody is there to answer a call.

All margin multipliers compose multiplicatively: `k_eff = k x global_k x stale_factor`, where `stale_factor` applies to IM only (section 5.4).

## 4. Instrument coverage

| Payoff                                | Margined by this model | Notes                                                                                                                                                                                                                  |
| ------------------------------------- | ---------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `Linear` (forward, NDF, dated future) | Yes                    | No settlement cap. Replaces the bounded design of PR #86.                                                                                                                                                              |
| `Call`, `Put`                         | Yes                    | The buyer pays the premium at trade time. A long option counts at mark in equity and its scenario losses never exceed that mark, so a long option needs no cash beyond the premium already paid. Sellers are margined. |
| `Binary`, `Categorical`               | No, unchanged          | Loss is bounded by one unit per contract, so full collateralization stays correct and simple, as on prediction markets. May move into the risk matrix later (open question 16.1).                                      |
| ARS instruments                       | Fully collateralized   | See section 9.4: risk-based margin for ARS would exceed the notional, so it is stated plainly as full collateral.                                                                                                      |

Every contract on ICDC settles in cash in USD, so for us any currency forward is economically an NDF. Whether a currency is "NDF" in the wider market only matters for where its fixing comes from and for where offshore demand is concentrated.

## 5. Prices

### 5.1 Index

The index `S` of each underlying is the robust median of several sources (section 9.5; for crypto at launch, XRC computes that median itself): outliers beyond `outlier_band` from the median are dropped, and a new index value may move at most `jump_limit` from the previous one per update. A move beyond the limit is accepted only once a second update confirms it.

### 5.2 Mark

- **`Linear`**: `F = S x (1 + (r_quote - r_base) x T)`, with `T` the time to expiry in years and `r_quote`, `r_base` configured money-market rates per currency (simple interest). Carry is applied from day one: for high-carry currencies (ARS, BRL, INR, MXN) the forward differs from spot by tens of percent a year, and marking at spot would create fictitious profit. Once a series is liquid, its mark is the mid of the order book, bounded within `mark_band` of the carry-adjusted model value.
- **`Call`, `Put`**: Black-76 on `F`. The volatility is implied from the order book when quotes exist and lie within `iv_band` of the model volatility of section 6, otherwise the model volatility. Time to expiry is measured in **volatility time** (section 6.3).
- **Liquidation uses the mark**, never a single raw index print. For `Linear`, the mark carries an exponential average of the observed basis, so one manipulated index print cannot by itself trigger liquidations.

### 5.3 Model marks do not create withdrawable cash

Unrealized gains on a position whose mark comes from a model (any option marked with model volatility, any `Linear` series without a liquid book) count towards margin but are not withdrawable until realized by a trade or at settlement. A change of a model parameter can therefore move margin requirements, but never pays cash out of the system.

### 5.4 Staleness and deleveraging-only mode

If the index of an underlying cannot be built (fewer sources than its quorum agree, or the latest value is older than `stale_after`), the underlying enters **deleveraging-only mode**:

1. new risk-increasing trades are rejected, except trades that take over a position being liquidated;
2. IM for any remaining risk-increasing activity is multiplied by `stale_multiplier`; MM is **not** raised, so staleness by itself never pushes an account into liquidation;
3. liquidations continue on the last valid mark, which widens by the volatility elapsed since it was set;
4. the mode ends as soon as the quorum is restored.

## 6. Volatility

### 6.1 Base estimate: EWMA

On log returns `r` of the index, sampled at a fixed interval:

```
sigma2_t = lambda x sigma2_(t-1) + (1 - lambda) x r_(t-1)^2
```

Default `lambda = 0.94` for daily sampling (RiskMetrics). Recent returns weigh more, with weights decaying exponentially. EWMA reacts within days to a change in regime while needing no fitting, which keeps it reproducible on chain.

### 6.2 Floor (anti-procyclicality)

```
sigma_used = max(sigma_ewma, floor_ratio x sigma_long_run)
```

`sigma_long_run` is measured over the full available history, which includes the stressed periods of section 8.1. The floor applies everywhere volatility is used: in the price range of the risk matrix, in option marks, and in the historical-simulation check. Together with the stressed-period weight of section 8.1, this follows two of the anti-procyclicality tools required of EU central counterparties (a floor tied to a long lookback, and at least a 25% weight on stressed observations).

### 6.3 Volatility time and event weights

Foreign-exchange option desks do not treat every day as equal. Each future interval `i` carries a weight `w_i`:

- normal trading interval: `w = 1`;
- weekends and holidays: `weekend_weight` (`0.3` for FX, whose market closes from Friday to Sunday evening New York time; crypto trades continuously and keeps `1`);
- scheduled events: higher, for a central-bank decision, a CPI or payrolls release, an election, an option expiry.

Variance over a horizon is then

```
variance(horizon) = sigma_used^2 x sum(w_i x dt_i)   over the intervals i in the horizon
```

**Event calendar.** Each underlying has a calendar of `{ time, weight, label }` entries stored on chain. It is not empty by default: it is pre-filled with the recurring events of each currency (FOMC, ECB, BoJ, BoE, SNB, RBA, BoC, RBNZ, Banxico, BCB and the other central banks of section 9.1, US CPI and payrolls) and with option expiries. For a currency pair, the calendar is the union of both currencies' calendars.

**Calibration.** Each event type's weight is estimated from history as the ratio between realized variance on past occurrences of that event and on ordinary days, and reviewed periodically.

**No cliff.** An event's extra weight phases in linearly over the MPOR before it, instead of switching on the moment it enters the horizon, so there is no single minute at which margin jumps and participants can position around it.

### 6.4 Manual risk multiplier

Each underlying has a multiplier `k`, bounded to `[1, k_max]`, applied to the final margin. The risk administrator can raise it immediately for an event nobody scheduled (a sudden headline, a depeg, a market closure). Lowering it goes through the timelock of section 12. A global multiplier `global_k` with the same rules applies to all underlyings. Every change emits an event.

### 6.5 Unscheduled jumps

A jump that no calendar announced cannot be forecast. It is covered in layers: the extended table and the volatility-up scenarios of the risk matrix (section 7), the volatility floor, the fast reaction of EWMA, the manual multiplier, and finally liquidation plus the default fund. This is a stated limitation, not a solved problem.

## 7. Risk matrix

The margin method is **Deribit's portfolio margin**, adopted as Deribit publishes it, with two changes: the price range of each underlying follows its volatility (section 7.1) instead of being set by hand, and positions in different underlyings never offset, as in Deribit's cross portfolio margin. Starting values of the crypto parameters are Deribit's public parameters (`public/pme/get_params`) as read on 5 December 2026; ICDC owns them from then on and changes them only through section 12.

For an account, positions are grouped by underlying. Each group is revalued at mark under every scenario `s` of its risk matrix, giving `pnl_s = value_s - value_now`. Offsets inside a group are recognized; offsets across underlyings come later, if ever (phase 9).

### 7.1 Main table

**Price moves.** Nine buckets `i = -4, ..., +4`, the underlying moving by `i / 4 x PR`, with the price range

```
PR = max(pr_min, z x sigma_used x sqrt(volatility time over MPOR))      (z = 2.58 for 99.5%)
```

`sigma_used` is the floored, event-weighted volatility of section 6, so the range widens before a central-bank meeting and never collapses in a calm market. `pr_min` is Deribit's fixed range where Deribit publishes one (BTC 14%, ETH 16%, SOL 24%, ICP 30%) and has no fixed minimum for currencies, whose range comes from volatility alone. For BTC at 50% annual volatility over a 5-day MPOR the formula gives about 15%, next to Deribit's 14%.

**Volatility moves.** Each price bucket is revalued three times: implied volatility unchanged, up, and down. The shocks are relative and asymmetric, because implied volatility rises in a crash far more than it falls in a rally (BTC implied volatility rose by more than half in a day in March 2020):

- up by `vol_range_up`, applied to at least `min_volatility_for_shock_up`;
- down by `vol_range_down`;
- both scaled by time to expiry, stronger on short expiries than on long ones, with the exponents `short_term_vega_power` and `long_term_vega_power`.

Deribit publishes the parameters of this scaling but not its formula. The exact formula is taken from Deribit's position builder, matched on test portfolios, before phase 6 ships.

The main table has 27 scenarios per underlying (9 price moves by 3 volatility states).

### 7.2 Extended table

Large moves for large short positions far out of the money, which the main table does not reach:

- crypto: `-66%`, `-33%`, `+50%`, `+100%`, `+200%`, `+300%`, `+400%`, `+500%`, as Deribit;
- currencies: `-3`, `-2`, `+2`, `+3` times `PR`.

Extended scenarios use only the volatility-up state. Their PnL counts only in part, so that only very large positions are affected:

```
margin_multiplier = extended_table_factor x PR / |move|
adjusted_pnl      = pnl x margin_multiplier
dampened          = min((max(|move| / PR, 1) - 1) x extended_dampener, |adjusted_pnl|)
```

and the loss that counts is `|adjusted_pnl| - dampened` when `adjusted_pnl` is a loss. `extended_dampener` is an amount in USD per underlying.

### 7.3 Delta shock

A large directional position cannot be closed within the MPOR at the mark. The delta shock charges for it, and replaces a separate concentration add-on.

- `delta_long` is the net delta of long options; `delta_rest` the net delta of short options and `Linear` positions. Long-option delta counts only where it offsets `delta_rest`:

```
delta_for_shock = | min(max(delta_long + delta_rest, delta_rest), 0) |   if delta_rest < 0
                  | max(min(delta_long + delta_rest, delta_rest), 0) |   if delta_rest >= 0
```

- The charge grows with the excess over a liquidity threshold and is capped:

```
delta_shock = min( max(delta_for_shock x S - delta_liquidity_threshold, 0) x delta_for_shock x delta_increment,
                   max_delta_shock x S x delta_for_shock )
```

### 7.4 Roll shock

Positions on different expiries of the same underlying offset in the main table, but their carry does not move together: a long forward for March against a short forward for December is not flat. Per expiry `e`, with `net_delta_e` and `delta_rest_e` as above in USD:

```
minimum_roll    = sum_e min_annualised_move x |clamped(net_delta_e, delta_rest_e)|
annualised_roll = clamped( sum_e max(exp(annualised_move_risk x years_e) - 1, min_annualised_move) x net_delta_e,
                           sum_e max(exp(annualised_move_risk x years_e) - 1, min_annualised_move) x delta_rest_e )
roll_shock      = max(minimum_roll, annualised_roll)
```

where `clamped(a, b)` is the same expression as `delta_for_shock` with `delta_long + delta_rest` replaced by `a` and `delta_rest` by `b`.

### 7.5 Collateral

- Collateral that is also an underlying (ckBTC, ckETH, ICP) enters the risk matrix of that underlying as a long position, as equity does in Deribit's cross portfolio margin, so a BTC forward collateralized in ckBTC shows its doubled exposure.
- Other collateral is valued with a haircut at least equal to the IM rate of a standalone long position in that asset (Deribit applies 2% to USDT).
- Collateral prices come from the same index pipeline as underlyings (section 9.5). The single-principal `update_asset_price` path is retired for every asset the index prices. A stablecoin keeps it until a pushed source exists: XRC builds its USD from the stablecoins themselves, so it cannot show one losing its peg.
- Fully collateralized instruments (`Binary`, `Categorical`, ARS) keep their reserved margin, which is subtracted from equity before the IM check.

### 7.6 Margin

```
worst_case = max(0, -min(pnl_s))   over the main and extended tables
IM_group   = k_eff x (worst_case + delta_shock + roll_shock)
IM_account = sum(IM_group) over underlyings + IM of open orders
MM_account = mm_ratio x IM_account
```

The worst case is the worst tested scenario, not the most an account can lose: that gap is what liquidation and the default fund are for.

### 7.7 Computation on the Internet Computer

A full revaluation per account per heartbeat would not fit. The engine computes risk arrays, as SPAN and Deribit do:

1. once per heartbeat, for every series, compute the PnL of one contract under every scenario (35 per crypto underlying, 31 per currency);
2. for every account, margin is a weighted sum of risk arrays by position size, followed by a minimum and the two shocks: cheap vector arithmetic, no option pricing per account;
3. accounts are re-margined in bounded batches, prioritized by distance to MM, and immediately on any price move beyond a threshold.

All arithmetic is fixed point with documented rounding, so that anyone with read access can reproduce a margin figure exactly. A measured instruction and cycle budget per heartbeat is a deliverable of phase 6.

## 8. Historical simulation and stress: checks, not the margin

The risk matrix sets the margin. Two heavier methods check it and size the default fund; neither runs per account per heartbeat.

### 8.1 Filtered historical simulation (validation)

Once a day, per underlying, on reference portfolios (a long and a short of each tenor, a short straddle, a risk reversal):

1. **Window.** The last `hs_lookback` of daily index returns, **plus fixed stressed periods**, weighted to at least `stressed_weight` of the scenario set: for crypto March 2020 and May and November 2022; for FX 2008, the CHF floor removal of January 2015 and March 2020.
2. **Horizon.** Returns over the MPOR, as overlapping sums of daily log returns.
3. **Rescaling.** Each return is rescaled by `sigma_now / sigma_then`, both EWMA, with the floor of section 6.2 applied to `sigma_now` and the event weights of section 6.3.
4. **Measure.** Expected Shortfall at 99%: the average of the losses beyond the 99% quantile.

If Expected Shortfall exceeds the risk-matrix margin of a reference portfolio, the underlying is flagged and its parameters are reviewed (section 14). Until the review, the risk administrator can raise `k` at once.

### 8.2 Stress scenarios (default fund)

A fixed list per underlying of historical extremes, applied as price shocks in both directions, for example the EUR/CHF move of 15 January 2015 and the BTC move of 12 March 2020. They size the default fund (Cover 2, section 10.5) and drive the quarterly reverse stress tests; they do not enter the margin of an account.

### 8.3 Why the grid sets the margin

|                                  | Risk matrix (Deribit portfolio margin)  | Filtered historical simulation |
| -------------------------------- | --------------------------------------- | ------------------------------ |
| Scenarios                        | 31 to 35 per underlying                 | hundreds per underlying        |
| Cost on chain                    | low enough to run every heartbeat       | too high per account           |
| Transparency                     | every scenario and parameter is visible | depends on the full history    |
| Familiar to participants         | yes, the same method as Deribit         | to CCP members (Eurex, LCH)    |
| Captures the real shape of tails | through the extended table and floors   | yes                            |

Cost and transparency decide: the grid is what an account is margined on, and historical simulation is the check that it is not too low.

## 9. Underlyings and data

### 9.1 Initial list

Currencies are stored as one series each against USD. Any cross is derived from them, for example `GBP/JPY = GBP/USD x USD/JPY`, so the 28 crosses among the G10 currencies need no history of their own. For history, both legs come from the same source and fixing time (FRED H.10), which keeps crosses consistent. Live crosses are derived from live legs taken at the same instant.

| Group         | Underlyings                                | History source                                                                            | Notes                                                                                                                |
| ------------- | ------------------------------------------ | ----------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------- |
| Crypto        | BTC, ETH, SOL, ICP (vs USD)                | Coinbase Exchange public daily candles (USD pairs); Binance (USDT pairs) as a cross-check | Continuous calendar. SOL and ICP history starts in 2021.                                                             |
| G10           | EUR, GBP, JPY, CHF, AUD, CAD, NZD (vs USD) | Federal Reserve H.10 daily rates via FRED; ECB reference rates as a cross-check           | All 28 crosses derived                                                                                               |
| Asia          | CNY, KRW, TWD, INR, SGD (vs USD)           | Federal Reserve H.10 via FRED                                                             | KRW, TWD, INR and CNY trade offshore as NDFs; see 9.3 for CNY and SGD                                                |
| Latin America | BRL, MXN (vs USD)                          | Federal Reserve H.10 via FRED                                                             | BRL trades offshore as an NDF                                                                                        |
| Latin America | CLP (vs USD)                               | Banco Central de Chile, "dólar observado" (also the NDF fixing)                           | The observed dollar averages the previous day, so this index lags the market by about a day; quoted against USD only |
| Latin America | ARS (vs USD)                               | Banco Central de la República Argentina, official reference rate (Communication A 3500)   | Fully collateralized, section 9.4                                                                                    |

FRED series identifiers: `DEXUSEU` (EUR), `DEXUSUK` (GBP), `DEXJPUS` (JPY), `DEXSZUS` (CHF), `DEXUSAL` (AUD), `DEXCAUS` (CAD), `DEXUSNZ` (NZD), `DEXCHUS` (CNY), `DEXKOUS` (KRW), `DEXTAUS` (TWD), `DEXINUS` (INR), `DEXSIUS` (SGD), `DEXBZUS` (BRL), `DEXMXUS` (MXN). Some are quoted as USD per unit and others as units per USD; the loader normalizes every series to USD per unit of currency. H.10 rates are daily but published weekly, so FRED serves the backfill only, never live prices. All identifiers, and the ARS and CLP sources, are confirmed against the providers before the backfill runs.

Excluded for now:

- **HKD**: a hard peg to USD with near-zero volatility, whose only real risk is a break of the peg. CNY and SGD differ: they move within managed bands and have real day-to-day volatility. HKD can be added later with a peg-break stress scenario.
- **CNH** (offshore yuan): no free official history on the same fixing as the other currencies.

### 9.2 Loading and provenance

1. **Backfill, once.** An off-chain script downloads each series from its source, normalizes it and uploads it in chunks through an endpoint of the risk administrator. Each upload records the source, the series identifier, the first and last date, and a SHA-256 hash of the canonical data. An upload becomes active only after the timelock of section 12, so the hash can be checked against the public source **before** the data is used, not only after.
2. **Then, on chain.** After the backfill the canister appends one observation per `sampling_interval` from its own index.
3. **Gaps.** FX holidays are not filled in. Returns are computed between consecutive observations and weighted by the volatility time that elapsed between them.

Footprint: ten years of daily data is about 3,650 values per series.

### 9.3 Calendars and managed regimes

- **Crypto** trades continuously: every day has weight 1.
- **FX** carries `weekend_weight` on weekends and holidays.
- **CHF** was held at a 1.20 floor against the euro from September 2011 to 15 January 2015. That period understates CHF volatility, so the floor and the January 2015 stressed period dominate it.
- **CNY** trades within a band around the People's Bank of China daily central parity, and **SGD** within the Monetary Authority of Singapore policy band. Both get `floor_ratio = 1.0` (volatility never below its long-run level) and mandatory stress scenarios, and their central-bank decisions are in the event calendar.

### 9.4 ARS

The Argentine peso cannot be margined on risk:

- the official rate is administered and moves in small daily steps, so its historical volatility badly understates the risk;
- it is devalued in steps: on 13 December 2023 the official rate went from about 366 to 800 per dollar, a loss of more than half its value in a day;
- several exchange rates coexist (official, "blue", CCL), so every ARS contract's resolution clause names the fixing exactly.

A margin covering a repeat of December 2023 in either direction, with a meaningful buffer, exceeds the notional of the contract. ARS instruments are therefore **fully collateralized**, stated plainly rather than disguised as a risk-based margin, and use a payoff whose loss is bounded by that collateral.

### 9.5 Live prices

The guiding constraint is cost: the design picks the cheapest option that stays verifiable.

| Option                                                                             | What it provides                                                                | Cost (13-node subnet)                                                                                              | Limits                                                                                          |
| ---------------------------------------------------------------------------------- | ------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------ | ----------------------------------------------------------------------------------------------- |
| Exchange Rate Canister (XRC)                                                       | Crypto rates at minute granularity; fiat rates once a day from 11 central banks | 20M cycles per fiat/fiat or cached request, 260M when one asset is crypto or USDT (1B attached, the rest refunded) | No intraday FX; TWD, CLP and ARS are not supported                                              |
| HTTPS outcalls to a data API                                                       | Whatever the API provides                                                       | Depends on `max_response_bytes`: about 110M cycles for a 10 KB response, up to about 20B at the 2 MB default       | Every node calls the API, so free tiers run out 13 times faster; API keys sit in canister state |
| Off-chain price pushers (the existing oracle mechanism with authorized principals) | Any source, at any frequency                                                    | One batched update call per push, around 10M to 15M cycles                                                         | Trust rests on the pushers, mitigated below                                                     |

Decision, taken on 5 December 2026:

1. **Crypto at launch: the index is XRC, every 5 minutes, with no pusher.** The canister asks XRC for each crypto underlying every `xrc_index_interval`. XRC already takes a robust median across several exchanges, and reports how many answered, which plays the role of the source quorum of section 5.1. The jump limit and the staleness rules of section 5 apply to the XRC value as to any other. Nothing runs outside the Internet Computer: no server, no pusher key to protect, no operator to trust. Phase 5 asks XRC once more immediately before executing any liquidation.
2. **FX when it is added: pushers, run as a Rust binary on a small always-on server.** XRC has fiat rates only once a day, so intraday FX needs pushers. The pusher is a single Rust binary (the language of the canisters, with `ic-agent` and the canister's own Candid types) that reads the sources once a minute and pushes all prices in one batched call; the canister builds the index with the robust median of section 5.1 and requires `pusher_quorum` agreeing sources. It runs on a small always-on virtual server. Considered and rejected: Cloudflare Workers (the owner prefers not to depend on Cloudflare), nibrun (its machines sleep after five idle minutes, which stops a loop that must run every minute) and Kyushu (an experimental request handler, not meant for production by its author, and it needs a server anyway). At launch the pushers are operated by the ICDC team, which is a stated trust limitation: independently operated pushers are added as they become available, and the set of pushers changes only through the timelock of section 12. Crypto may then also be pushed, with XRC turning into the check of the pushed index (agreement within `xrc_band`).
3. **FX daily check against XRC, where supported.** The daily XRC fiat rate is compared with the index at the same fixing; a persistent gap flags the underlying for review. It is not appended to the history, which keeps one fixing per series. TWD, CLP and ARS have no XRC rate.
4. **No HTTPS outcalls for live prices.**

Indicative cycle budget at launch: XRC charges 260M cycles per crypto request, so four requests (BTC, ETH, SOL, ICP) every 5 minutes cost about 0.3T cycles per day, roughly 110T cycles (about 110 XDR) per year. Once FX is added, one batched push per minute adds about 20B cycles per day and the daily XRC fiat comparison about 0.3B. The heartbeat itself is measured in phase 6. Data licensing of each free source is checked before use.

## 10. Lifecycle

### 10.1 Pre-trade

Order placement and execution check `equity_after_trade >= IM_after_trade` on the whole account, across all venues. This replaces the per-position `get_required_margin` reservation.

### 10.2 Option premium

The option buyer pays the premium to the seller at trade time, in place of the earlier rule under which neither side paid and both locked collateral.

### 10.3 Mark-to-market

On a heartbeat (the timer mechanism already used by settlement), risk arrays are refreshed and accounts are re-margined as in section 7.7. Unrealized PnL counts in equity immediately; a daily settlement moves realized-price PnL into cash as variation margin. Model-marked gains stay non-withdrawable (section 5.3).

### 10.4 Liquidation

When `equity < MM`:

1. the account is flagged; the owner and its agents can no longer place or cancel orders on it;
2. the engine closes positions incrementally, one step per heartbeat, each time choosing the instrument that contributes most to the worst scenario of the risk matrix, so it never closes one leg of a hedge and leaves the other; if that instrument cannot trade, it moves to the next one;
3. each closure is first offered to the order book within `liquidation_slippage` of the mark;
4. if the book cannot absorb it, contracted market makers are offered the position (Deribit's liquidity support), and then the **default fund takes it over** at the mark minus `liquidation_discount`, into a fund-owned account, and unwinds it over time;
5. a liquidation fee, capped at the remaining equity, goes to the default fund;
6. liquidation stops as soon as `equity >= MM` again; the account stays reduce-only until `equity >= IM`.

This is Deribit's incremental liquidation, without its delta hedging through perpetuals, which ICDC does not list.

### 10.5 Default fund and default waterfall

Margin is sized for high-confidence losses, but a market can move faster than liquidation can close a position. The **default fund** pays for that gap. It replaced the earlier `INSURANCE_FUND` storage, which was funded only by settlement fees and never drawn on.

**Funding.** A share of every fee goes to the default fund: trading fees, settlement fees and the full liquidation fee. The share is `default_fund_fee_share` while the fund is at or above its target, and rises to `default_fund_fee_share_below_target` while it is below. The treasury may seed it (open question 16.3).

**Target size: Cover 2.** The fund plus the protocol tranche must be able to absorb the simultaneous default of the two accounts that would leave the largest uncovered loss under the stress scenarios of section 8.2, after their own margin. This is the standard of the CPMI-IOSCO principles for systemically important central counterparties. The target is recomputed on every heartbeat and published.

**Open interest cap.** While the fund is below target, a trade that would raise the Cover 2 requirement above `fund + protocol_tranche` is rejected. Growth of the venue is bounded by the resources that stand behind it, from day one.

**Waterfall.** When liquidation leaves an account with negative equity, the loss is covered in this order:

1. the defaulting account's own margin and collateral;
2. the **protocol tranche** (`protocol_tranche`, from protocol fee income held in the treasury): the clearing operator's own money, consumed before anyone else's, as EU rules require of central counterparties;
3. the default fund;
4. **auto-deleveraging**: the remaining opposite positions of the same series are reduced pro rata to their unrealized profit, at the mark adjusted slightly in their favour, as Deribit does; this never opens a new position;
5. only if a loss is still left, it is socialized across the accounts that were profitable on the day.

Every draw on the fund, and every step of the waterfall that is reached, emits an event. No administrative path can withdraw from the default fund (section 12).

### 10.6 Expiry

Positions settle against the oracle fixing and their margin is released. The earlier settlement aborted the whole series with `SolvencyViolation` if the system could not pay. Under this model an account with negative equity at settlement goes into the waterfall of section 10.5 instead, and the series settles for everyone else.

## 11. Accounts, venues and delegation

### 11.1 One account, many venues

A clearing house is where trades from different venues meet. A participant (a trader, a market maker, a fund) holds **one** clearing account. It can trade on several connected venues (exchanges, order books, OTC platforms), and every trade, wherever it was executed, lands in that one account. A long bought on venue A and a short sold on venue B net to zero exposure, and the participant posts margin once, on the net portfolio, instead of capitalizing each venue separately.

### 11.2 Venues

A venue is a registered engine in the registry. It submits matched trades to the clearing for accounts that have authorized it. This replaces the current controller-only `submit_matched_trade`. Each trade records the venue it came from, for audit and for per-venue liquidity statistics. Onboarding criteria for venues are open question 16.4.

### 11.3 Delegation

The account owner grants scoped, revocable permissions to other principals, called agents: a venue, a market maker's trading system, a risk dashboard.

| Permission      | Allows                                                   |
| --------------- | -------------------------------------------------------- |
| `ReadPositions` | Read the account's positions, margin, equity and history |
| `Trade`         | Submit orders and trades on the account's behalf         |

Each grant can be limited by venue, by underlying or series, by maximum IM it may consume, by maximum notional, and by expiry date. The owner can revoke any grant at any time with immediate effect. Every action an agent takes emits an event attributed to that agent, so the owner keeps a complete audit log.

Visibility follows from this: positions are readable by the owner, by agents holding `ReadPositions`, and by the risk function. Methods, parameters, historical series, the default fund, the Cover 2 target and aggregate open interest per series are public.

## 12. Governance and admin powers

- **Roles are separate.** A risk administrator changes risk parameters, the event calendar and `k`. A treasury administrator manages protocol fee income. Neither can do the other's job.
- **Hard bounds.** Every risk parameter has a minimum and maximum fixed in code (for example `k` within `[1, 3]`); no administrator can set a value outside them.
- **Asymmetric speed.** Changes that raise margin take effect immediately, within the bounds. Changes that lower margin, change the pusher set, or activate a backfill upload wait behind a public timelock of `timelock_duration` and can be inspected before they take effect.
- **No withdrawal from the default fund.** The existing withdrawal path for the insurance fund (`FundType::Insurance` in `src/clearing/src/api/admin/api.rs`) is removed. The fund is only ever drawn by the waterfall.
- Long-term governance (controllers, an SNS DAO, or a risk committee) is open question 16.2.

## 13. Parameters

Per underlying, all stored on chain and readable through a query endpoint. Crypto values of the risk matrix are Deribit's on 5 December 2026 (BTC; ETH, SOL and ICP differ where shown); currency values are ours, to be calibrated (section 14).

| Parameter                                       | Default                                                                         | Meaning                                                                                             |
| ----------------------------------------------- | ------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------- |
| `lambda`                                        | 0.94                                                                            | EWMA decay                                                                                          |
| `sampling_interval`                             | 1 day                                                                           | Return sampling interval                                                                            |
| `weekend_weight`                                | 0.3 for FX, 1 for crypto                                                        | Volatility-time weight of closed days                                                               |
| `floor_ratio`                                   | 0.75 (1.0 for CNY, SGD)                                                         | Volatility floor as a fraction of long-run volatility                                               |
| `mpor`                                          | 5 days for every underlying at launch                                           | Margin period of risk; lowered per underlying, through the timelock, once liquidity is demonstrated |
| `confidence`                                    | 99.5% (`z = 2.58`)                                                              | Confidence of the price range                                                                       |
| `pr_min`                                        | BTC 14%, ETH 16%, SOL 24%, ICP 30%; none for currencies                         | Minimum price range of the main table                                                               |
| `vol_range_up`, `vol_range_down`                | BTC and ETH 0.40 and 0.25; SOL and ICP 0.50 and 0.30; currencies 0.30 and 0.20  | Relative volatility shocks                                                                          |
| `min_volatility_for_shock_up`                   | BTC and ETH 0.50; SOL and ICP 0.60; currencies 0.10                             | Volatility floor of the up shock                                                                    |
| `short_term_vega_power`, `long_term_vega_power` | 0.30 and 0.13                                                                   | Scaling of the volatility shocks by time to expiry                                                  |
| `extended_table_factor`                         | 1.0                                                                             | Share of extended-table PnL that counts at the range                                                |
| `extended_dampener`                             | BTC and ETH 200,000 USD; others 25,000 USD                                      | Dampener of the extended table                                                                      |
| `delta_liquidity_threshold`                     | BTC and ETH 20,000,000 USD; SOL 5,000,000 USD; ICP and currencies 2,000,000 USD | Dollar delta above which the delta shock applies                                                    |
| `delta_increment`                               | BTC 5e-5; ETH 4e-6; SOL 5e-6; ICP 5e-5; currencies 5e-5                         | Delta shock per unit of excess                                                                      |
| `max_delta_shock`                               | BTC and ETH 0.10; others 0.20                                                   | Cap of the delta shock, as a fraction of dollar delta                                               |
| `annualised_move_risk`, `min_annualised_move`   | BTC and ETH 0.05 and 0.005; others 0.10 and 0.01                                | Roll shock                                                                                          |
| `mm_ratio`                                      | 0.8                                                                             | Maintenance as a fraction of initial                                                                |
| `k`                                             | 1.0, bounded to `[1, 3]`                                                        | Manual risk multiplier                                                                              |
| `event_calendar`                                | pre-filled (section 6.3)                                                        | Scheduled events with weights                                                                       |
| `hs_lookback`, `stressed_weight`                | 2 years and 25%                                                                 | Historical-simulation check (section 8.1)                                                           |
| `outlier_band`, `jump_limit`                    | crypto 2% and 10%; FX 0.5% and 3%                                               | Index robustness (section 5.1)                                                                      |
| `stale_after`                                   | 15 minutes                                                                      | Index staleness bound                                                                               |
| `stale_multiplier`                              | 1.5                                                                             | IM multiplier in deleveraging-only mode                                                             |
| `mark_band`, `iv_band`                          | 1% and 25%                                                                      | Bounds of book-derived marks around the model                                                       |

Global:

| Parameter                             | Default                                      | Meaning                                                        |
| ------------------------------------- | -------------------------------------------- | -------------------------------------------------------------- |
| `heartbeat_interval`                  | 1 minute                                     | Re-margining and liquidation cadence                           |
| `global_k`                            | 1.0, bounded to `[1, 3]`                     | Multiplier applied to every underlying                         |
| `xrc_index_interval`                  | 5 minutes                                    | Cadence of the XRC index for crypto                            |
| `pusher_quorum`                       | 2 of 3                                       | Agreeing sources needed to build a pushed index (FX)           |
| `xrc_band`                            | 2%                                           | Maximum gap between a pushed crypto index and XRC              |
| `liquidation_fee`                     | 0.5% of notional, capped at remaining equity | Paid to the default fund                                       |
| `liquidation_slippage`                | 1%                                           | Book execution limit around the mark                           |
| `liquidation_discount`                | 2%                                           | Discount at which the default fund takes a position over       |
| `default_fund_fee_share`              | 20%                                          | Share of every fee paid to the default fund at or above target |
| `default_fund_fee_share_below_target` | 50%                                          | Share while the fund is below target                           |
| `default_fund_target`                 | Cover 2                                      | Size target of the default fund plus protocol tranche          |
| `protocol_tranche`                    | 10% of the target                            | Protocol money consumed before the default fund                |
| `timelock_duration`                   | 48 hours                                     | Delay of margin-lowering and other sensitive changes           |

Defaults are starting points to be calibrated per underlying (section 14) and are subject to the bounds and timelocks of section 12.

## 14. Calibration, backtesting and validation

- **Daily backtest** per underlying of two measures separately: the unfloored historical-simulation measure of section 8.1, with a two-sided Kupiec proportion-of-failures test (it should breach about as often as its confidence implies), and the effective IM of the risk matrix, with a one-sided test (it must not breach more often than allowed).
- **Daily check** of the risk matrix against historical simulation on reference portfolios (section 8.1).
- **Parameter drift**: Deribit's public parameters are compared monthly with ours for the underlyings both list; a gap is reviewed, not copied automatically.
- **Monthly** sensitivity analysis of margins to each parameter, and **quarterly** reverse stress tests (which moves would exhaust the default fund).
- Breaches beyond tolerance trigger a parameter review.
- Material changes of the model or its parameters are validated by someone other than their author before activation, in the spirit of the independent validation EU rules require.
- Margin levels are tracked over time to detect procyclical swings.

## 15. Implementation phases

Each phase is its own small, verifiable change. Margin is never reduced before the machinery to liquidate exists.

1. **Governance and history.** Role separation, parameter bounds, the timelock, removal of the default-fund withdrawal path; price history storage, the timelocked backfill endpoint with provenance, daily sampling; EWMA, floor, pre-filled event calendar and manual multiplier.
2. **Prices.** Crypto index from XRC every 5 minutes with jump limit and staleness, carry-adjusted marks, implied-volatility marks with model fallback, deleveraging-only mode; collateral moved onto the same pipeline. The FX pusher (section 9.5, decision 2) comes with the first FX underlying.
3. **Options on the margin model.** The premium paid at trade time, and `Call` and `Put` settlement and margin rebuilt on this model, with tests that prove both sides of every position.
4. **Stress library.** Fixed stressed periods and stress scenarios per underlying, for the default fund and the historical-simulation check (section 8).
5. **Liquidation and default fund, on the current margin.** Heartbeat re-margining, IM and MM checks, incremental liquidation, default-fund takeover, waterfall with auto-deleveraging, open interest cap; settlement routed through the waterfall.
6. **Switch to risk-based IM.** Risk arrays, main and extended tables, delta and roll shocks, collateral in the risk matrix, account-level pre-trade check, matched against Deribit's position builder on test portfolios; the daily historical-simulation check; measured instruction and cycle budget.
7. **Accounts, venues and delegation.** Venue-authorized trade submission, `ReadPositions` and `Trade` grants with limits and audit events. Independent of the risk engine, so it can run in parallel from phase 1.
8. **`Linear` forwards and NDFs** on the new engine, without `settlement_cap` (the reworked PR #86).
9. **Offsets across underlyings.**

## 16. Open questions

1. Should `Binary` and `Categorical` stay fully collateralized, or move into the scenario engine?
2. Who governs the parameters long term: controllers, an SNS DAO, or a risk committee?
3. Does the treasury seed the default fund at launch, and with how much? Until then the open interest cap of section 10.5 bounds the venue.
4. What are the onboarding criteria for venues and, later, for contracted market makers who take over liquidated positions?
5. Which intraday FX feeds the pushers use for the G10 currencies, subject to their licence terms?

## 17. References

- CME Group, _CME SPAN: Standard Portfolio Analysis of Risk_, methodology overview.
- CME Group, _SPAN 2_ framework documentation.
- Eurex Clearing, _Prisma: Portfolio-based Risk Management_, methodology description.
- Commission Delegated Regulation (EU) No 153/2013 (EMIR RTS on requirements for central counterparties): Article 24 (99% for exchange-traded, 99.5% for other instruments), Article 25 (lookback), Article 26 (2 days for exchange-traded, 5 days for other instruments), Article 28 (anti-procyclicality), Articles 47 to 59 (model validation and backtesting).
- Regulation (EU) No 648/2012 (EMIR), Article 45: default waterfall and the CCP's own resources ahead of non-defaulting members.
- CPMI-IOSCO, _Principles for Financial Market Infrastructures_ (2012): Principle 4, Credit risk (Cover 2); Principle 6, Margin.
- J.P. Morgan and Reuters, _RiskMetrics Technical Document_ (1996): EWMA volatility.
- Hull, J. and White, A. (1998), "Incorporating volatility updating into the historical simulation method for value-at-risk", _Journal of Risk_.
- Basel Committee on Banking Supervision (2019), _Minimum capital requirements for market risk_: Expected Shortfall.
- Kupiec, P. (1995), "Techniques for verifying the accuracy of risk measurement models", _Journal of Derivatives_.
- Black, F. (1976), "The pricing of commodity contracts", _Journal of Financial Economics_.
- Clark, I. J. (2011), _Foreign Exchange Option Pricing: A Practitioner's Guide_, Wiley: volatility time and event weights.
- Board of Governors of the Federal Reserve System, _H.10 Foreign Exchange Rates_, via FRED (Federal Reserve Bank of St. Louis).
- European Central Bank, _Euro foreign exchange reference rates_.
- DFINITY, _Exchange rate canister_ documentation and source (`github.com/dfinity/exchange-rate-canister`): request cost, data cadence, supported forex sources.
- Deribit, _Portfolio Margin_, _Liquidations_, _Insurance Fund_ and _Auto-Deleveraging (ADL)_ support articles, and the public API `public/pme/get_params` (read on 5 December 2026): the risk matrix of section 7, its starting parameters, incremental liquidation and the end of the waterfall.
