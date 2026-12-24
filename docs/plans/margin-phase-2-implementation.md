# Implementation plan: margin model, phase 2

Phase 2 of [`docs/risk/margin-model.md`](../risk/margin-model.md) (section 15): prices. It builds on phase 1 ([`margin-phase-1-implementation.md`](margin-phase-1-implementation.md)): the risk administrator role, the timelock, `RISK_STATE`, the price history and the volatility estimate.

Approved on 5 December 2026 with the decisions recorded in section 9.5 of the design: at launch the crypto index comes from the Exchange Rate Canister (XRC) every 5 minutes, with no pusher. Pushers arrive with FX, as a Rust binary on a small always-on server; nothing of them is built in this phase.

**What changes for users.**

1. Collateral that has an index (ckBTC, ckETH, ICP) is priced by the index instead of by `update_asset_price`. This moves the price that equity and withdrawals already read today.
2. When the index of an underlying is stale, risk-increasing trades and orders on its series, and withdrawals by accounts exposed to it, are rejected (deleveraging-only mode, section 5.4 of the design).

**What does not change.** Margin is still computed by `get_required_margin` with full collateral. Settlement keeps its oracle fixing. Marks (section 5.2) are not part of this phase: they will be built later, with another model.

## 1. Decisions

1. **The crypto index is XRC.** Every `xrc_index_interval` (5 minutes) the canister asks XRC for `BASE/USD` for each configured underlying. XRC already takes a robust median across exchanges, so the canister does not compute one.
2. **The source quorum comes from XRC's metadata.** `ExchangeRateMetadata::base_asset_num_received_rates` is the number of exchanges that answered for the base asset; a rate with fewer than `min_sources` is not accepted. `base_asset_num_queried_sources` is recorded next to it.
3. **Jump limit and staleness apply to the XRC value**, as section 5.1 of the design requires of any index. A failed XRC call is recorded and retried at the next interval; the index goes stale after `stale_after` without an accepted value.
4. **Stablecoins stay on `update_asset_price`.** XRC does not return a market USD rate for them: it builds its USD reference from the stablecoins themselves (`stablecoin.rs`: the USDT/USD rate is the inverse of the stablecoin, USDC or USDS against USDT, most consistent with the others, and with two candidates that is USDC). A request for `USDC/USD` therefore returns USDC against itself, exactly 1 by construction, and `USDT/USD` returns USDT against USDC. Neither would show a depeg against the dollar. ckUSDC and ckUSDT keep their manual price until a pushed source exists (with FX).
5. **Consequence stated plainly**: XRC's "USD" for crypto is USDC, so the crypto index is BTC against USDC. In a USDC depeg it drifts from BTC against the dollar by the size of the depeg. This is a limit of the launch source, recorded here and in the PR.
6. **Index state lives inside `RiskState`**, as a new optional field `prices: Option<PriceState>`. An `opt` field decodes from a phase-1 blob as `None`, so no migration is needed whichever of phase 1 and phase 2 deploys first, and the timelock that already lives in `RiskState` executes the price actions.
7. **Daily sampling at the backfill's own time.** Crypto history comes from Coinbase daily candles, which close at 00:00 UTC; the first accepted index value observed within an hour after 00:00 UTC becomes the previous day's point. The phase-1 hourly sampler timer, `SAMPLER_ENABLED`, `SAMPLE_MAX_AGE_NS` and its read of `ASSET_METRICS` are removed (they would be dead code). FX, when it arrives, samples at noon New York, the time of the H.10 rates it is backfilled from; nothing of that is coded now.
8. **Retirement of `update_asset_price` asset by asset.** It is rejected for an asset priced by an index once that index has been accepted at least once; for every other asset it keeps working, so no collateral is left without a price during the transition.
9. **XRC types from the official `ic-xrc-types` crate**, and the XRC canister id is stored state (mainnet `uf6dk-hyaaa-aaaaq-qaaaq-cai` by default) that a controller can change, so PocketIC tests and a local replica run against DFINITY's published `xrc_mock`.
10. **One timer, self-rescheduling.** After each round it schedules the next one with the current `xrc_index_interval`, so changing the interval needs no timer bookkeeping. `post_upgrade` restarts it.

## 2. Scope

### 2.1 Index (doc sections 5.1 and 9.5)

For each configured underlying, each round:

1. **Call** `get_exchange_rate { base_asset: { symbol: xrc_symbol, class: Cryptocurrency }, quote_asset: { symbol: "USD", class: FiatCurrency }, timestamp: None }` with 1B cycles attached. XRC charges 260M (20M when it answers from its cache) and refunds the rest; checked in the XRC documentation and source. Bounded wait.
2. **Validate**: `Ok` result; base and quote as requested; `rate > 0`; the rate's timestamp not more than a minute ahead of the canister's clock (further ahead it would hold back every later rate) and later than the current index's (an older or repeated answer changes nothing, rule 15); `base_asset_num_received_rates >= min_sources`. The rate is converted from XRC's `metadata.decimals` to `Fixed`.
3. **Jump limit**: if there is no current value, the candidate is accepted. If the candidate is within `jump_limit` of the current value, it is accepted and any pending jump is cleared. Otherwise, if a pending jump exists, the candidate is later than it and within `jump_limit` of it (the market stayed at the new level), the jump is confirmed and the candidate accepted. Otherwise the candidate becomes (or replaces) the pending jump.
4. **Accepted**: the index takes the candidate (price, XRC timestamp, sources). In the same step the collateral asset mapped to the underlying (`UnderlyingRiskParams::oracle_asset_id`, which phase 1 holds; its documentation changes from "sampler source" to "collateral asset priced by this index") gets the new `price_usd` and `last_updated_ns`, and the daily point is appended when due (decision 7).
5. **Source generation**: a change of source (the symbol, through the timelock, or the XRC canister) starts the index over: value and pending jump are cleared, since neither may anchor or confirm a rate from another source, and the index's `source_generation` moves on. A round hands back the generation it fetched under, and a rate from an older one, still in flight when the source changed, is discarded.
6. **Recorded**: every round stores the last attempt and its outcome (`Accepted`, `JumpPending`, `TooFewSources`, `Rejected`, `CallFailed`), so a failing source is visible.

**Staleness** is a pure function of the state and the clock, evaluated where it matters (the gates, the queries), so no timer flips it: an index is stale when it has never been accepted or when its value is older than `stale_after`. A jump held unconfirmed does not refresh the value, so a disputed price goes stale like a missing one and cannot hide behind the last good value.

Audit: transitions only (first value, jump pending, jump confirmed), never each round.

### 2.2 Collateral on the index (doc section 7.5)

- Accepted values write `ASSET_METRICS[asset].price_usd` (12 decimals) and `last_updated_ns`. An asset is mapped to at most one underlying, so its price never depends on the order in which indices are updated.
- `update_asset_price` on such an asset returns the new error `PricedByIndex`. A new variant in a returned Candid type is an incompatible change for clients that decode it strictly, so the PR carries the breaking-change marker.

### 2.3 Deleveraging-only mode (doc section 5.4)

While an index is stale, for every series whose underlying maps to it (`BASE` or `BASE/USD`, decided by one function in `risk/`; Binary and Categorical excluded, as their loss is bounded by their collateral):

1. A trade is rejected if it increases the absolute position of either side (`TradeError::DeleveragingOnly`); a trade that only reduces is accepted. Placing a limit order is checked the same way, against the position the order would lead to.
2. A collateral withdrawal is rejected if the account holds collateral priced by a stale index or a position on a series mapped to one: its equity rests on a price nobody is confirming.
3. `k_eff` gains its `stale_factor` (`stale_multiplier` while the underlying is in deleveraging-only mode, that is stale after a first value: an index that never had one gates nothing and multiplies nothing) in the published reading; nothing consumes `k_eff` before phase 6.

The gates apply only to an underlying whose index has been accepted at least once, so configuring an index cannot freeze its series before XRC first answers, and the deploy itself changes nothing until an index is configured.

Not in this phase: the exception for trades that take over a liquidated position, and liquidation on the last valid mark (both phase 5).

### 2.4 Governance (doc section 12)

The index now moves a live price, so phase 1's rule applies: a change that weakens it waits behind the timelock, a change that tightens it is immediate.

| Change                                                             | Speed                                                                    |
| ------------------------------------------------------------------ | ------------------------------------------------------------------------ |
| First configuration of an underlying's index                       | Immediate (the gates start only after the first value)                   |
| Raise `min_sources`, lower `jump_limit` or `stale_after`           | Immediate                                                                |
| Any loosening, or a change of `xrc_symbol` (it changes the source) | Timelocked (`TimelockedAction::ChangeIndexParams`, with `from` and `to`) |
| Shorten `xrc_index_interval`                                       | Immediate                                                                |
| Lengthen `xrc_index_interval`                                      | Timelocked (`ChangeXrcIndexInterval`)                                    |
| Change the XRC canister                                            | Controller only, immediate, audited                                      |
| `stale_multiplier`                                                 | Immediate in this phase: nothing consumes it until phase 6               |

A pending change records its `from` value and is rejected at execution if the value moved (phase 1's rule).

## 3. Parameters

Per underlying:

| Parameter     | Default                     | Bounds                         |
| ------------- | --------------------------- | ------------------------------ |
| `xrc_symbol`  | none (set at configuration) | 1 to 16 characters of `A-Z0-9` |
| `min_sources` | 3                           | [1, 16]                        |
| `jump_limit`  | 10%                         | [1%, 50%]                      |
| `stale_after` | 15 minutes                  | [5 minutes, 24 hours]          |

Global:

| Parameter            | Default                       | Bounds             |
| -------------------- | ----------------------------- | ------------------ |
| `xrc_index_interval` | 5 minutes                     | [1 minute, 1 hour] |
| `stale_multiplier`   | 1.5                           | [1, 3]             |
| XRC canister         | `uf6dk-hyaaa-aaaaq-qaaaq-cai` | any principal      |

Constants next to phase 1's bounds in `risk/params.rs`: the 1B cycles attached to an XRC call, the one-hour sampling window after 00:00 UTC.

Cost: four crypto underlyings every 5 minutes, at most 260M cycles each, about 0.3T cycles a day, about 110 XDR a year at most (less when XRC answers from its cache). The design's budget of section 9.5 first assumed six requests including the two stablecoins, which this phase does not make.

## 4. Pull requests

| PR  | Purpose                                                                                                                                                    | Depends on |
| --- | ---------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------- |
| A   | The XRC index: state, the timer, quorum from metadata, jump limit, staleness, collateral on the index, daily sampling, governance (sections 2.1, 2.2, 2.4) | #159       |
| B   | Deleveraging-only gates on trades, orders and withdrawals (section 2.3)                                                                                    | A          |

Both are drafts until #159 lands (`docs/ai/pr-and-ci.md` section 3). Marks (section 5.2 of the design) are not in this phase.

## 5. Files

| File                                                       | Content                                                                                                 |
| ---------------------------------------------------------- | ------------------------------------------------------------------------------------------------------- |
| `src/clearing/src/risk/index.rs`                           | `PriceState`, `IndexParams`, `UnderlyingIndex`, acceptance with quorum and jump limit, staleness (pure) |
| `src/clearing/src/risk/xrc.rs`                             | The XRC call, the self-rescheduling timer, applying a round to `RISK_STATE` and `ASSET_METRICS`         |
| `src/clearing/src/risk/params.rs`                          | New bounds, defaults and constants                                                                      |
| `src/clearing/src/risk/timelock.rs`, `risk/state.rs`       | `ChangeIndexParams`, `ChangeXrcIndexInterval`; index configuration and execution; daily sampling        |
| `src/clearing/src/risk/sampler.rs`                         | Removed                                                                                                 |
| `src/clearing/src/api/risk/{api,params,results,errors}.rs` | Endpoints of section 6                                                                                  |
| `src/clearing/src/api/admin/api.rs`                        | `update_asset_price` rejects index-priced assets                                                        |
| `src/clearing/src/lib.rs`                                  | The timer on `init` and `post_upgrade`; sampler removed                                                 |
| `Cargo.toml`, `src/clearing/Cargo.toml`                    | `ic-xrc-types`                                                                                          |
| `scripts/download.xrc_mock.sh`, `scripts/build.sh`         | The pinned `xrc_mock` wasm for the integration tests                                                    |
| `src/clearing/tests/it/prices.rs`                          | Integration tests                                                                                       |
| `docs/ai/{structure,reusability}.md`                       | The new files and shared functions (rule 13)                                                            |
| PR B: `trade/`, `api/trade/`, `api/collateral/api.rs`      | The gates                                                                                               |

## 6. Endpoints

Updates:

| Endpoint                                                                               | Caller     | Effect                                                                    |
| -------------------------------------------------------------------------------------- | ---------- | ------------------------------------------------------------------------- |
| `set_index_params { underlying, xrc_symbol, min_sources, jump_limit, stale_after_ns }` | risk admin | Section 2.4: first configuration and tightening applied, the rest pending |
| `set_xrc_index_interval { interval_ns }`                                               | risk admin | Shortening applied, lengthening pending                                   |
| `set_stale_multiplier { multiplier }`                                                  | risk admin | Applied                                                                   |
| `set_xrc_canister { canister_id }`                                                     | controller | Applied                                                                   |

Queries, public: `get_index { underlying }` (value, XRC timestamp, sources, status `Live`/`Stale`/`JumpPending`, pending jump, last attempt), `list_indices`, `get_price_params`. `get_volatility` gains the `stale_factor` in `k_eff` (PR B).

## 7. Storage and upgrade

- `RiskState.prices: Option<PriceState>`, an `opt` field: a phase-1 blob decodes with `None`, which restores an empty `PriceState`. Tested with a phase-1 `RiskState` shadow.
- `TimelockedAction` gains two variants; old blobs decode because a variant type accepts any subset of its cases.
- `post_upgrade` restarts the index timer and no longer arms the sampler.
- Not touched: `StableState`, `ASSET_METRICS`, `Series`.

## 8. Tests

Unit: acceptance of a first value, within the limit, a pending jump, its confirmation only by a later value near it, its replacement; too few sources; an older or equal timestamp ignored; decimal conversion from XRC's `decimals`; staleness from age, including while a jump waits; sampling only within the hour after 00:00 UTC and only once; governance (first configuration, tightening immediate, loosening and symbol change pending with `from`, a moved value rejected at execution); a phase-1 `RiskState` decodes with `prices = None`.

Integration (PocketIC, `xrc_mock`): an index configured and fed by the timer; the collateral price of the mapped asset follows it and `update_asset_price` on it is rejected; a jump held then confirmed; a failed call recorded; staleness after time advances with the mock failing; the history point after 00:00 UTC; an upgrade keeps the index and the timer.

PR B adds: on a stale index, a risk-increasing trade, a risk-increasing order and a withdrawal rejected, a reducing trade accepted; a fresh value restores all three; Binary unaffected; an index never accepted gates nothing.

Every write is checked to be idempotent by running it twice (rule 15).

## 9. Deviations from the design

- **No outlier band and no source median in the canister**: XRC computes the median across exchanges; the canister enforces the count of sources, the jump limit and staleness.
- **Stablecoins are not on the index** (decision 4), and the crypto index is quoted against USDC (decision 5).
- **No price heartbeat**: the XRC timer drives updates and staleness is evaluated lazily. The design's one-minute heartbeat belongs to re-margining, from phase 5.
- **`stale_multiplier` is only published** in `k_eff` until phase 6 consumes it.
- **Marks are deferred** to a later phase with another model.
- **The FX daily check against XRC is deferred with FX.** The fresh XRC call before a liquidation is phase 5.
