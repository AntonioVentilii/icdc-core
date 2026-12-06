# Implementation plan: margin model, phase 2

Phase 2 of [`docs/risk/margin-model.md`](../risk/margin-model.md) (section 15): prices. It builds on phase 1 ([`margin-phase-1-implementation.md`](margin-phase-1-implementation.md)): the risk administrator role, the timelock, `RISK_STATE`, the price history and the volatility estimate.

**What changes for users.** Two things become live in this phase, and nothing else:

1. Collateral that has an index (ckBTC, ckETH, ICP, and the stablecoins once mapped) is priced by the robust index instead of by `update_asset_price`. This moves the price that equity and withdrawals already read today.
2. When the index of an underlying is stale, risk-increasing trades on its series and withdrawals that depend on its price are rejected (deleveraging-only mode, section 5.4 of the design).

**What does not change.** Margin is still computed by `get_required_margin` with full collateral. Marks are computed and published but nothing reads them into equity, margin, settlement or withdrawals: that is phases 5 and 6. Settlement keeps its oracle fixing.

## 1. Decisions

1. **Index state lives inside `RiskState`**, as a new optional field `prices: Option<PriceState>`. An `opt` field decodes from a phase-1 blob as `None`, so no migration is needed whichever of phase 1 and phase 2 deploys first, and the timelock that already lives in `RiskState` can execute price actions without a second state.
2. **The quorum counts sources, not pushers.** A source is a public venue a pusher reads (for example `coinbase`, `kraken`, `ecb`). Each source contributes one value (the median of the pushers that reported it), and an index update needs at least `min_sources` sources agreeing within `outlier_band`. A separate `min_pushers` sets how many distinct pushers must have contributed. At launch there is one pusher, operated by the ICDC team, so `min_pushers = 1`: this is the stated trust limitation of section 9.5, and raising it later is immediate.
3. **Pushes drive everything, no price timer.** The index, the staleness transition back to live, the daily history sample and the collateral price are all updated inside the push call that changes them. Staleness to stale is evaluated lazily from the last accepted update time wherever it matters (trade gate, withdrawal gate, queries), so nothing needs a timer to flip it. The only timers are the two XRC checks. This keeps the cost to one update call per push.
4. **The daily sampler samples the index at a fixed UTC cut**, 16:00 UTC (close to the 4 p.m. London fixing and to the H.10 noon New York rate in winter): the first accepted index update at or after the cut appends the day's point. The phase-1 hourly sampler timer, `SAMPLER_ENABLED`, `SAMPLE_MAX_AGE_NS` and the read of `ASSET_METRICS` are removed (they would be dead code).
5. **Underlyings are currencies against USD.** An index exists per currency (`BTC`, `EUR`, `JPY`, ...), in USD per unit, the same unit as the history. A series' `underlying` is read as `BASE/QUOTE` (or `BASE` alone, meaning `BASE/USD`), and its spot is `index(BASE) / index(QUOTE)` with `index(USD) = 1`. Crosses therefore need no index of their own and use legs taken at the same instant, as section 9.1 requires. A series whose underlying does not parse, or whose legs have no index, has no spot and no mark, and is not touched by the gates (prediction markets keep working as today).
6. **`update_asset_price` is retired asset by asset.** For an asset that an index prices (`UnderlyingRiskParams::oracle_asset_id`, which phase 1 already holds), `update_asset_price` is rejected; for any other asset it keeps working, so no collateral is left without a price during the transition. The endpoint is removed in a later PR once every enabled asset is mapped.
7. **Marks are computed in queries.** Queries cost the canister no cycles, so `get_marks` computes Linear and option marks on demand, including the implied-volatility solve, and nothing is cached. Phase 5 adds the heartbeat that needs marks inside update calls, and it will reuse the same pure functions.
8. **Option volatility is in volatility time.** Black-76 takes the total variance to expiry, `v = sigma^2 x volatility time to expiry`, with `sigma` the daily volatility of phase 1 and the event calendar of section 6.3. No annualization is needed, and an option over a central-bank meeting is marked with that meeting's weight.
9. **XRC through a configurable canister id**, defaulting to the mainnet XRC (`uf6dk-hyaaa-aaaaq-qaaaq-cai`), so PocketIC tests run against DFINITY's published `xrc_mock` wasm.
10. **Separation of roles.** A pusher can be neither a controller nor a risk administrator, and the reverse, as phase 1 already does between controllers and risk administrators. Pushers can only push.

## 2. Scope

### 2.1 Pushers (doc sections 9.5 and 12)

- `RiskState.prices.pushers: BTreeSet<Principal>`.
- Adding a pusher is proposed by a risk administrator and goes through the timelock (`TimelockedAction::AddPricePusher`). Removing one is immediate, by a risk administrator or a controller (it can only reduce trust): an emergency brake.
- A principal that is a controller or a risk administrator cannot be added; the push guard rejects a pusher that has since become one.

### 2.2 Index (doc section 5.1)

`push_index_prices { quotes }` takes a batch of quotes `{ underlying, source, price, observed_at_ns }`.

Validation, all before any write: the caller is a pusher; at most `MAX_QUOTES_PER_PUSH` (256) quotes; every underlying has index parameters; `source` is 1 to 32 characters of `a-z0-9_-`; `price > 0`; `observed_at_ns <= now` and `now - observed_at_ns <= quote_max_age`. A quote not newer than the stored one for the same `(underlying, source, pusher)` is ignored, so a retried push changes nothing (rule 15).

Then, for each underlying the batch touched:

1. **Fresh quotes**: those within `quote_max_age` of now. Per source, the median of its pushers' quotes.
2. **Robust median**: `m` is the median of the source values. Sources further than `outlier_band` from `m` are dropped. If fewer than `min_sources` remain, or fewer than `min_pushers` distinct pushers contributed to them, the index is **not** updated (no quorum).
3. **Candidate**: the median of the remaining sources.
4. **Jump limit**: if the candidate moves more than `jump_limit` from the current index, it becomes a **pending jump** and the index keeps its value. A later candidate, built only from quotes observed after the pending one, within `outlier_band` of it, **confirms** the jump and is accepted. A candidate back near the current index clears the pending jump.
5. **Accepted**: the index takes the candidate, `updated_at_ns = now`. Then, in the same call: the collateral asset mapped to this underlying gets the new `price_usd` and `last_updated_ns` (section 2.6); if it is at or after today's cut and the history has no point for today, the day's point is appended (section 2.7).

**Staleness** is a pure function of the state and the clock: an index is stale when it was never accepted, or `now - updated_at_ns > stale_after`. A pending jump older than `stale_after` makes it stale as well, so a disputed price cannot hide behind the last good one forever.

**Closed markets**: FX indices go stale over the weekend because nobody pushes. That is intended: the market is closed, and the gates of section 2.5 then behave as an exchange would.

Audit: transitions only (became live, became stale, jump pending, jump confirmed), never each push.

### 2.3 Marks (doc section 5.2)

Pure functions in `risk/marks.rs`, exposed through `get_marks { series_ids }`:

- **Spot** `S` of a series from its legs (decision 5).
- **`Linear`**: `F = S x (1 + (r_quote - r_base) x T)`, `T` in calendar years to expiry, rates from `money_market_rates` (one map, per currency, USD included). If the series' own book has both a best bid and a best ask, with a spread within `book_max_spread`, the mark is the book mid clamped to `F x (1 +- mark_band)`. Otherwise it is `F`.
- **`Call`, `Put`**: Black-76 on `F`, discounted at the USD rate: `DF = exp(-r_USD x T)`. The volatility is the phase-1 `sigma_used` (the EWMA while the history is provisional, flagged in the result). If the book has both sides within `book_max_spread`, the implied volatility of the book mid is solved by bisection inside `[sigma x (1 - iv_band), sigma x (1 + iv_band)]`; if the mid lies outside the prices at the two ends of that interval, the model volatility is used, which is exactly the design's rule.
- Every mark carries its **source**: `Book` or `Model`. That is the field phases 5 and 6 need to keep model gains out of withdrawable cash (section 5.3). In this phase nothing reads marks into equity, so there is nothing to enforce yet; the plan says so rather than claiming it.
- **Binary** and **Categorical** have no mark here: they stay fully collateralized (section 4 of the design).
- Fixed-point additions to `risk/fixed.rs`: `exp` (range reduction by powers of two and a series, the same technique as `ln`) and the standard normal CDF (a published rational approximation with absolute error below `10^-7`). Both are unit tested against known values.

Deferred to phase 5: the exponential average of the Linear basis (section 5.2, third bullet). Its only purpose is to stop one manipulated print from triggering liquidations, and there are no liquidations until phase 5.

### 2.4 XRC checks (doc section 9.5)

- **Crypto**, every `xrc_check_interval` (default 15 minutes): for each underlying with an `xrc_symbol` of class crypto, one call `get_exchange_rate(BASE crypto / USD fiat)` with 1B cycles attached (260M charged, the rest refunded; confirmed in the XRC documentation and source). The result `{ xrc_rate, xrc_timestamp, index_at_check, deviation, agrees }` is stored, with `agrees = |index / xrc - 1| <= xrc_band`. One call in flight per underlying; a failed call is recorded and simply retried at the next interval.
- `xrc_confirms(underlying)` is the check phase 5 calls before each liquidation (a fresh call, not the stored one). It ships here, unit tested, and has no caller until then.
- **FX, daily**, at 01:00 UTC: for each FX underlying with an `xrc_symbol` of class fiat, the XRC rate for the previous day (`timestamp` at its start; 20M cycles each) is compared with that day's history point. The two are different fixings (central-bank rates against our 16:00 UTC cut), so the band is wider (`fx_xrc_band`) and only a gap on `fx_xrc_strikes` consecutive days flags the underlying for review. TWD, CLP and ARS have no XRC rate and are skipped.
- A disagreement is published and audited. In this phase it has no other effect: blocking liquidation on it is phase 5's job.

### 2.5 Deleveraging-only mode (doc section 5.4)

While an index is stale, for every series with that index among its legs (Binary and Categorical excluded, as their loss is bounded by their collateral):

1. A trade is rejected if it increases the absolute position of either side (`TradeError::DeleveragingOnly`); a trade that only reduces is accepted. Placing a limit order is checked the same way, against the position it would lead to.
2. A collateral withdrawal is rejected if the account holds collateral priced by a stale index or a position on such a series: its equity rests on a price nobody is confirming.
3. `k_eff` gains its `stale_factor` (`stale_multiplier` while stale, 1 otherwise) in the published reading. Nothing consumes `k_eff` before phase 6.

The gates apply only to an underlying whose index has been accepted at least once. Configuring index parameters for an underlying therefore cannot freeze its series before the first quorum, and the deploy itself changes nothing until pushers are added and pushing.

Not in this phase: the exception for trades that take over a position being liquidated, and liquidation on the widened last mark (both phase 5).

### 2.6 Collateral on the same pipeline (doc section 7.5)

- An accepted index update writes `ASSET_METRICS[asset].price_usd` (12 decimals) and `last_updated_ns` for the asset that `UnderlyingRiskParams::oracle_asset_id` maps to that underlying. That field already exists in phase 1; its documentation changes from "sampler source" to "collateral asset priced by this index".
- `update_asset_price` on such an asset returns the new error `PricedByIndex`. This adds a variant to a returned Candid type, which is a breaking interface change for clients that decode it strictly: the PR carries the breaking-change marker.
- Stablecoins (ckUSDC, ckUSDT) get their own underlyings (`USDC`, `USDT`) with pushed quotes, so every collateral price comes from one pipeline and a depeg is seen like any other move (open question 7.1).

### 2.7 History sampling (doc section 9.2)

- The day's point is appended by the push that first updates the index at or after the 16:00 UTC cut (decision 4), through phase 1's `append_if_new`, so a second push the same day appends nothing.
- No point is written on a day the index never updates after the cut: returns are computed between consecutive observations and weighted by elapsed volatility time (phase 1), so a missing day is a gap, not an error.
- The junction between the backfill (H.10, noon New York) and the live samples (16:00 UTC) mixes two fixing times for at most one return. That is noise well inside the floor, and is stated rather than corrected.

### 2.8 Governance of the new parameters (doc section 12)

Index parameters now move a live price (collateral). Following phase 1's rule, a change that weakens the index waits behind the timelock and a change that tightens it is immediate:

| Change                                                                                                              | Speed                                                                                                                                                                        |
| ------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Add a pusher                                                                                                        | Timelocked                                                                                                                                                                   |
| Remove a pusher (risk administrator or controller)                                                                  | Immediate                                                                                                                                                                    |
| Narrow `outlier_band` or `jump_limit`; raise `min_sources` or `min_pushers`; shorten `quote_max_age`, `stale_after` | Immediate                                                                                                                                                                    |
| The opposite of any of these                                                                                        | Timelocked                                                                                                                                                                   |
| First configuration of an underlying's index                                                                        | Immediate (gates start only after the first accepted value)                                                                                                                  |
| `xrc_symbol`, XRC intervals and bands, `money_market_rates`, `mark_band`, `iv_band`, `book_max_spread`              | Immediate in this phase: nothing consumes them into margin or liquidation yet. Phase 5 or 6 moves their loosening direction behind the timelock, as phase 1 did for `lambda` |

A pending change records its `from` value and is rejected at execution if the value moved (phase 1's rule).

## 3. Parameters

Per underlying (in `PriceState.index_params`):

| Parameter       | Default                                                     | Bounds               |
| --------------- | ----------------------------------------------------------- | -------------------- |
| `outlier_band`  | crypto 2%, FX 0.5%                                          | [0.1%, 10%]          |
| `jump_limit`    | crypto 10%, FX 3%                                           | [1%, 50%]            |
| `min_sources`   | crypto 3, FX 2                                              | [2, 16]              |
| `quote_max_age` | 2 minutes                                                   | [30 seconds, 1 hour] |
| `stale_after`   | 15 minutes                                                  | [1 minute, 24 hours] |
| `xrc_symbol`    | the currency code where XRC has it (none for TWD, CLP, ARS) |                      |

Global (in `PriceState.global`):

| Parameter            | Default                          | Bounds                          |
| -------------------- | -------------------------------- | ------------------------------- |
| `min_pushers`        | 1                                | [1, 8]                          |
| `xrc_canister`       | `uf6dk-hyaaa-aaaaq-qaaaq-cai`    | any principal (controller only) |
| `xrc_check_interval` | 15 minutes                       | [5 minutes, 24 hours]           |
| `xrc_band`           | 2%                               | [0.5%, 10%]                     |
| `fx_xrc_band`        | 1.5%                             | [0.5%, 10%]                     |
| `fx_xrc_strikes`     | 3 days                           | [1, 10]                         |
| `stale_multiplier`   | 1.5                              | [1, 3]                          |
| `mark_band`          | 1%                               | [0.1%, 10%]                     |
| `iv_band`            | 25%                              | [5%, 100%]                      |
| `book_max_spread`    | 20% of mid                       | [0.1%, 100%]                    |
| `money_market_rates` | empty (0 for a missing currency) | [-10%, 200%] per year           |

`MAX_QUOTES_PER_PUSH` (256), the 16:00 UTC sampling cut and the 01:00 UTC FX check time are constants in `risk/params.rs` next to phase 1's bounds. Defaults for crypto and FX come from the underlying's group, which `set_index_params` takes explicitly (no list of currencies is written in code).

## 4. Files

| File                                                       | Content                                                                               |
| ---------------------------------------------------------- | ------------------------------------------------------------------------------------- |
| `src/clearing/src/risk/index.rs`                           | `PriceState`, quotes, robust median, quorum, jump confirmation, staleness (pure)      |
| `src/clearing/src/risk/legs.rs`                            | Parsing a series underlying into legs, spot from legs (the one place this rule lives) |
| `src/clearing/src/risk/marks.rs`                           | Carry forward, Black-76, implied-volatility bisection, book mid and its bounds        |
| `src/clearing/src/risk/fixed.rs`                           | `exp`, `norm_cdf`                                                                     |
| `src/clearing/src/risk/xrc.rs`                             | XRC request and response types, the call, check records, the two timers               |
| `src/clearing/src/risk/params.rs`                          | New bounds and defaults                                                               |
| `src/clearing/src/risk/timelock.rs`, `risk/state.rs`       | `AddPricePusher`, `LoosenIndexParams`, `LowerMinPushers`; push and pusher operations  |
| `src/clearing/src/risk/sampler.rs`                         | Removed; sampling moves into the push path                                            |
| `src/clearing/src/api/risk/{api,params,results,errors}.rs` | Endpoints of section 5                                                                |
| `src/clearing/src/guards.rs`                               | `caller_is_price_pusher`                                                              |
| `src/clearing/src/trade/service.rs`, `trade/rules.rs`      | The deleveraging-only gate on trades and order placement                              |
| `src/clearing/src/api/collateral/api.rs`                   | The deleveraging-only gate on withdrawals                                             |
| `src/clearing/src/api/admin/api.rs`                        | `update_asset_price` rejects index-priced assets                                      |
| `src/clearing/src/lib.rs`                                  | XRC timers on `init` and `post_upgrade`; sampler timer removed                        |
| `src/clearing/tests/it/prices.rs`                          | Integration tests                                                                     |
| `scripts/download.xrc_mock.sh`                             | Fetches the pinned `xrc_mock.wasm.gz` release for the integration tests               |
| `docs/ai/{structure,reusability,patterns}.md`              | The new module files, shared functions and the push pattern (rule 13)                 |

Types for XRC: the official `ic-xrc-types` crate, if the owner approves a new dependency (rule 12); otherwise the six Candid types are declared in `risk/xrc.rs` (about 60 lines, open question 7.4).

## 5. Endpoints

Updates:

| Endpoint                                      | Caller                   | Effect                                                                                |
| --------------------------------------------- | ------------------------ | ------------------------------------------------------------------------------------- |
| `push_index_prices { quotes }`                | pusher                   | Section 2.2; returns per underlying: updated, no quorum, jump pending, jump confirmed |
| `add_price_pusher { principal }`              | risk admin               | Proposes (timelocked); returns the action id                                          |
| `remove_price_pusher { principal }`           | risk admin or controller | Removes immediately                                                                   |
| `set_index_params { underlying, group, ... }` | risk admin               | Section 2.8: tightening applied, loosening pending                                    |
| `set_price_params { ... }`                    | risk admin               | Global parameters except `xrc_canister`; same rule                                    |
| `set_money_market_rate { currency, rate }`    | risk admin               | Immediate in this phase                                                               |
| `set_xrc_canister { principal }`              | controller               | Points the checks at another XRC (tests, or a DFINITY move)                           |

Queries, public: `get_index { underlying }` (value, `updated_at_ns`, status `Live`/`Stale`/`JumpPending`, sources used, pending jump), `list_indices`, `list_price_pushers`, `get_index_params`, `get_price_params`, `list_xrc_checks`, `get_marks { series_ids }` (per series: spot, forward, mark, source, volatility used and whether it is implied or model, time to expiry). `get_volatility` gains `stale_factor` in `k_eff`.

## 6. Storage and upgrade

- `RiskState.prices: Option<PriceState>`, an `opt` field: a phase-1 blob decodes with `None`, which restores an empty `PriceState` (no pushers, no indices, mainnet XRC). Tested with a phase-1 `RiskState` shadow, as phase 1 tested `StableState`.
- `TimelockedAction` gains three variants; old blobs decode because a variant type accepts any subset of its cases.
- Footprint: 20 underlyings x a few sources x a few pushers of quotes, a few kilobytes.
- `post_upgrade` re-arms the two XRC timers (interval timers do not survive an upgrade) and no longer arms the sampler.
- Not touched: `StableState` itself, `ASSET_METRICS` shape, `Series`.

## 7. Open questions for Antonio

1. **Stablecoins**: price ckUSDC and ckUSDT from pushed `USDC` and `USDT` quotes (recommended: one pipeline, a depeg is visible), or keep them pinned at 1 with a haircut and only monitor?
2. **Where the pusher runs**: the canister side is source-agnostic; the off-chain pusher (read the exchanges, sign, push once a minute) needs a home. Recommended: a Cloudflare Worker with a one-minute cron trigger, its key a Worker secret, about nothing a month; the alternative is a small always-on machine. It is a separate PR either way (section 9).
3. **FX intraday sources** (the design's open question 16.5): which feeds the pusher may use under their licence terms. Until decided, FX indices are not configured and FX series are unaffected.
4. **New dependency** `ic-xrc-types` for the XRC types, or local declarations?
5. **The 16:00 UTC cut**: fine, or 17:00 UTC (the H.10 noon New York rate in summer)?
6. **Withdrawal gate breadth** (section 2.5, point 2): block every withdrawal of an account exposed to a stale index (recommended, simple and safe for short outages), or value the stale collateral at zero and let the rest go through?

## 8. Tests

Unit:

- Robust median: odd and even counts, an outlier dropped, quorum lost below `min_sources` and below `min_pushers`, per-source median across pushers.
- Jump: a jump held, confirmed by a later observation, not confirmed by the same observation time, cleared by a return to the old level, stale after `stale_after`.
- Quotes: future, too old, non-positive, unknown underlying, bad source, oversized batch rejected; a repeated push changes nothing.
- Legs: `BTC`, `BTC/USD`, `USD/JPY`, `EUR/JPY`, an unparseable string, a missing leg.
- `exp` and `norm_cdf` against known values; Black-76 against textbook values and put-call parity; implied volatility round trip inside the band, model fallback outside it.
- Linear mark: carry sign for a high-yield quote currency, book mid clamped to the band, one-sided book ignored.
- Staleness gate: risk-increasing and reducing trades on a stale leg, an index never accepted (no gate), Binary and Categorical exempt.
- Governance: tightening immediate, loosening pending with its `from` value, a moved value rejected at execution, a pusher who became a risk administrator rejected.
- XRC: a disagreement beyond the band, the daily FX strike counter, a failed call recorded.
- Sampling: the first update after the cut appends, a second does not, an update before the cut does not.
- Upgrade: a phase-1 `RiskState` decodes with `prices = None`.

Integration (PocketIC), in `tests/it/prices.rs`, with the `xrc_mock` wasm:

- A pusher added through the timelock; a controller and a risk administrator refused as pushers; an outsider's push rejected.
- Pushes from three sources build an index; an outlier ignored; a jump held then confirmed; the collateral price of the mapped asset follows the index and `update_asset_price` on it is rejected.
- Time advanced past `stale_after`: a risk-increasing trade and a withdrawal rejected, a reducing trade accepted; a fresh push restores both.
- The history gains one point after the cut, and only one.
- The XRC timer runs, records agreement, then a disagreement after the mock rate moves.
- `get_marks` for a Linear series and a Call, model and book sources.
- Upgrade with pushers, indices and a pending loosening; the XRC timers still run after it.

Every write is checked to be idempotent by running it twice (rule 15).

## 9. Pull requests

The work splits by purpose (rule 2). Every PR is a draft that depends on #159 until it lands (`docs/ai/pr-and-ci.md` section 3):

| PR  | Purpose                                                                                                               | Depends on |
| --- | --------------------------------------------------------------------------------------------------------------------- | ---------- |
| A   | Pushers, the index, staleness, history sampling, collateral on the index (sections 2.1, 2.2, 2.6, 2.7, 2.8)           | #159       |
| B   | Deleveraging-only gates on trades and withdrawals (section 2.5): it touches the trade path, so it gets its own review | A          |
| C   | XRC checks (section 2.4)                                                                                              | A          |
| D   | Marks: `exp`, `norm_cdf`, Black-76, implied volatility, `get_marks` (section 2.3)                                     | A          |
| E   | The off-chain pusher (open question 7.2)                                                                              | A's Candid |

B, C and D are independent of one another and can be reviewed in parallel once A lands.

Estimated size, tests included: A about 1,500 lines, B about 400, C about 600, D about 900, E about 400.

## 10. Deviations from the design

- **The quorum counts sources, with a separate pusher count** (decision 2). The design's "2 of 3" did not say what was counted; counting sources is what makes a single pusher at launch meaningful, and `min_pushers` covers independence once more pushers exist.
- **No price heartbeat**: pushes drive updates and staleness is evaluated lazily (decision 3). The design's one-minute heartbeat belongs to re-margining, which starts in phase 5.
- **The XRC fiat rate is compared, not appended to the history.** Section 9.5 says the daily XRC rate is appended to the history; it is a different fixing from the live index, and mixing two fixings in one series would add noise to every return. The history stays one source per regime (backfill, then live samples).
- **The Linear basis average is deferred to phase 5** (section 2.3).
- **`stale_multiplier` is only published** in `k_eff` until phase 6 consumes it: full collateral is already the maximum loss, so multiplying it means nothing.
- **Marks are not cached** (decision 7).
- **Configuration of new parameters other than the index's** is immediate in this phase, for the same reason phase 1 gave: nothing consumes them into margin yet.
