# Implementation plan: liquidation and the default fund, on the current margin

Design phase 5 of [`docs/risk/margin-model.md`](../risk/margin-model.md) (section 15): "Liquidation and default fund, on the current margin. Heartbeat re-margining, IM and MM checks, incremental liquidation, default-fund takeover, waterfall with auto-deleveraging, open interest cap; settlement routed through the waterfall." It builds on the plans before it: [`margin-phase-1-implementation.md`](margin-phase-1-implementation.md) (roles, bounds, the timelock), [`margin-phase-2-implementation.md`](margin-phase-2-implementation.md) and [`margin-phase-3-implementation.md`](margin-phase-3-implementation.md) (the index and the marks), [`margin-options-implementation.md`](margin-options-implementation.md) (options and the gate on short options), [`margin-stress-implementation.md`](margin-stress-implementation.md) (the stress library), [`checked-amounts-implementation.md`](checked-amounts-implementation.md), [`ledger-transfer-reconciliation-implementation.md`](ledger-transfer-reconciliation-implementation.md) and [`position-novation-implementation.md`](position-novation-implementation.md).

**Status.** Approved by the maintainer, with the seventeen decisions of section 1.2 as written here. 5a is pull request #209. 5b is built by the pull request that carries this revision; section 10 says how each of its decisions is built.

**Two pull requests.** The phase does not fit one reviewable change, so it is built as two consecutive pull requests, each in its final form (section 4):

- **5a, the pull request that carries this plan: the default fund and the default waterfall, with settlement routed through it.** Liquidation needs the fund (its fee is paid to it and it takes positions over), and the waterfall at settlement needs nothing from liquidation, so the fund comes first.
- **5b: re-margining on a heartbeat, the IM and MM checks, incremental liquidation, the takeover by the fund, auto-deleveraging, the Cover 2 target and the open interest cap.**

**The principle behind the decisions.** The clearing is built to its final design, with no stopgap. When something an action depends on does not exist yet, the action is refused with an explicit error that names what it needs, or the rule says what holds while an input has no answer.

**What changes for users (5a).**

1. A series settles for everyone whatever the state of one account. An account that ends with negative equity and no position left is taken by the default waterfall: its collateral, the protocol tranche, the default fund, then the accounts that were profitable on the day, in that order, each step recorded and public.
2. The default fund of a balance domain is a clearing account owned by the clearing canister. Nobody can withdraw from it, trade on it, reassign it or move its positions.
3. Settlement fees are shared between the default fund and the protocol by `default_fund_fee_share`, and by `default_fund_fee_share_below_target` while the fund is below its target. The protocol's share fills the protocol tranche first, then goes to the Treasury.
4. Anyone can contribute to the default fund from a clearing account, one way.
5. Settling a series that nobody traded on this clearing records the settlement, with no position, instead of answering `Unauthorized`.

**What does not change.** Trading, margin per position (the current margin), the gate on short options, equity, withdrawals, marks, the stress library, position transfers between clearings.

## 1. Decisions

### 1.1 Settled by the design

1. **An account with negative equity at settlement goes into the waterfall, and the series settles for everyone else** (section 10.6). The check that stopped a whole series on the aggregate of the balance domain is taken out with its error, `SolvencyViolation`.
2. **The order of the waterfall** (section 10.5): the account's own margin and collateral, the protocol tranche, the default fund, auto-deleveraging, then the accounts that were profitable on the day.
3. **Nobody withdraws from the default fund** (sections 2 and 12).
4. **Every draw on the fund and every step of the waterfall that is reached is recorded and public** (section 10.5).
5. **A share of every fee goes to the default fund**, higher while it is below target (section 10.5); the protocol tranche is the operator's own money, consumed before the fund.
6. **Liquidation uses the mark**, never a raw index print (section 5.2), asks the Exchange Rate Canister once more before it executes (section 9.5), closes a step per heartbeat (section 10.4), and stops as soon as equity is back at MM.
7. **`MM = mm_ratio x IM`** (section 3), and phase 5 runs on the current margin: what the positions and the resting orders of an account reserve is its initial margin.

### 1.2 To confirm

**Decision 1 (to confirm): the default fund is a clearing account.** The fund of a balance domain is the cash balance, in that domain, of an account owned by the clearing canister's own principal (`default_fund_account`). Its size is that account's equity above what its positions reserve. Fees and contributions raise its cash, a draw lowers it, and in 5b a takeover is a trade with that account, margined like any other. No caller is ever that principal, and every path where a controller names an account (a matched trade, a reassignment, a position transfer) refuses it. What the insurance fund holds at the upgrade moves to it (section 7). Runner-up: a figure per domain next to the Treasury, with a separate account for the positions taken over. The positions would then be margined against money held somewhere else, with a transfer between the two at every takeover.

**Decision 2 (to confirm): the fund's money never reaches a ledger.** The fund holds internal USD, and collateral only as the waterfall seizes it (decision 4). It is drawn by the waterfall alone, inside the clearing, so it needs no listing of the internal asset and no withdrawal plan. `FundType::Insurance` stays in the type for the plans a saved state may hold; a refund of such a plan is credited to the Treasury. The Treasury keeps its withdrawal path as it is: listing the internal asset so that a Treasury withdrawal reaches its ledger stays the open design question of the ledger-transfer plan (section 6 there) and is not part of this phase. Runner-up: back the fund with a ledger subaccount of its own. Nothing would ever be paid from it.

**Decision 3 (to confirm): when an account is taken by the waterfall.** An account goes through the waterfall, in one balance domain, when its equity there is negative and it holds no position there. Its resting orders in the domain are cancelled first. While it still holds positions, liquidation (5b) closes them; until then it is looked at again each time one of its series settles. Runner-up: cover the negative equity at once, positions open. The fund would pay for a loss that closing the positions may still change.

**Decision 4 (to confirm): step 1 seizes the collateral in kind.** The account's collateral in the domain moves to the fund's account, and the account's cash is credited with its value after the haircut, which the fund's cash pays. The account ends flat, with no collateral and no debt, and what happens to the collateral's price afterwards is the fund's. The clearing never swaps assets, so the fund holds the collateral as it is and counts it at its haircut. The tokens stay in the vault, in the ledger subaccount they were deposited to. An asset that does not count in equity (disabled, or without a price) is left where it is. Runner-up: leave the collateral with the account against its negative cash. The account would keep the upside of an asset whose downside the fund already paid for.

**Decision 5 (to confirm): the last step.** What the tranche and the fund cannot pay is shared by the accounts that were profitable on the day, in proportion to their profit: the sum, over the UTC day of the shortfall, of the cash realised by settlement and redemption in that balance domain, when positive. No account pays more than that profit, and a profit counts only up to the equity the account holds, so a share never leaves its payer negative and an account that is itself under water shares nothing. Each share is recorded and shows in the account's history (`LossShared`). What is still left (rounding, or a day without enough profit) is carried by the fund as a deficit: its cash goes below what it needs, the figure is public, and fee income repays it first. Runner-up: share across every account by equity. Accounts that took no part in the day's markets would pay.

**Decision 6 (to confirm): auto-deleveraging has no step at settlement.** Auto-deleveraging closes open positions against one another when neither the book nor the fund can take them (5b). A settlement closes every position of the series itself, so the waterfall of an account that has no position left goes from the fund straight to the last step. Runner-up: reduce the payout of the series' winners first. That is the last step under another name, limited to one series.

**Decision 7 (to confirm): how fees are shared.** The settlement fee of a position is what the two ratios of `Config` charge together (`insurance_fund_fee_ratio` plus `protocol_fee_ratio`). `default_fund_fee_share` of it goes to the fund while the fund is at or above its target, `default_fund_fee_share_below_target` otherwise, rounded down; the rest is the protocol's. The protocol's part fills the protocol tranche of the domain up to `protocol_tranche_ratio x target`, and the rest goes to the Treasury. A target with no answer (decision 8) means the fund is below target and the tranche is not full. Defaults 20%, 50% and 10%, as the design. Runner-up: keep the insurance ratio as the fund's whole income and apply the share to the protocol fee alone. The design shares "every fee".

**Decision 8 (to confirm): the target has an answer or none.** The Cover 2 target of a domain is computed by the heartbeat of 5b. It has no answer until a first sweep completes, and whenever an account's stressed loss has none (an underlying without scenarios, a position without a mark). With no answer the fund counts as below target: the higher fee share applies, protocol fees go to the tranche, and (5b) the open interest cap refuses a trade that would raise the requirement. Runner-up: a target of zero when unknown. A figure that looks like an answer.

**Decision 9 (to confirm): seeding (open question 3 of the design).** Anyone, the protocol included, contributes to the fund of a balance domain from a clearing account: `contribute_to_default_fund` moves cash to the fund's account, one way, checked like a withdrawal (equity after the contribution covers the reserved margin). A contributor holding only collateral ends with a negative cash balance backed by it, as after a realised loss. No amount is fixed here: how much the protocol seeds at launch stays the owner's call. Runner-up: a controller moves money from the Treasury. The Treasury is one pool across balance domains and cannot say which domain's money it moves.

**Decision 10 (to confirm): governance of the fund's parameters.** The three ratios of decision 7 belong to the risk administrator, with bounds in `risk/params.rs`: shares 5% to 100% with the below-target share never under the other, tranche ratio 5% to 50%. A change that raises any of them and lowers none applies at once; any other waits behind the timelock (`ChangeDefaultFundParams`). Runner-up: the controller sets them in `Config`. Fees to the fund are a risk parameter, and section 12 keeps the two roles apart.

**Decision 11 (to confirm): the gate on short options stays shut after this phase.** `risk::margin_engine_active()` says whether liquidation **and** risk-based initial margin run. After phase 5 liquidation exists, but a short option still reserves nothing: it would open with no initial margin, and an account is liquidated when its equity falls below a share of an initial margin that would be zero. So no short `Call` or `Put` becomes allowed in this phase, on any margin; phase 6 switches the gate on, in that one function, together with the margin that sizes a short. What remains closed until then is exactly what the options plan lists. Runner-up: open the gate with full collateral for a short put. An interim margin, which the options plan already turned down.

**Decision 12 (to confirm, built in 5b): margin of an account on the current margin.** Per balance domain: `IM` is the account's reserved margin (positions and resting orders), `MM = mm_ratio x IM` with `mm_ratio` 0.8 (bounds 0.5 to 1), equity is cash plus collateral after haircut. A position reserves its largest loss today, so unrealised profit does not enter equity before phase 6. Runner-up: `MM = IM` for reservations that are full collateral, keeping `mm_ratio` for the risk-based margin of phase 6. An account opened exactly at its margin would be liquidated by the first tick of its collateral.

**Decision 13 (to confirm, 5b): the heartbeat.** `heartbeat_interval` 1 minute (bounds 10 seconds to 10 minutes; shortening applies at once). A beat re-margins 200 accounts from a cursor and runs one liquidation step for at most 20 accounts, the furthest below MM first; an account in liquidation is read again by its step on every beat. It starts no new step once the message has used 2 billion instructions. The measured budget is the deliverable of phase 6. Runner-up: every account on every beat. It does not fit a message once accounts are many.

**Decision 14 (to confirm, 5b): the liquidation step.** A flagged account's resting orders are cancelled, which frees what they block. Then each beat closes one step: 20% of the position chosen (`liquidation_step`, at least one contract), or less when less brings equity back to MM. The position chosen is the one that reserves most among those whose series has a liquidation mark; a series without one (`Binary`, `Categorical`, an underlying without an index) cannot trade for the engine and is skipped, its loss stays bounded by what it reserves, and the waterfall takes what is left at settlement. Runner-up for the size: the whole position in one step. Runner-up for the series without a mark: the mid of its book, which one resting order can move.

**Decision 15 (to confirm, 5b): who takes a step over, and the fee.** First the book, against resting orders within `liquidation_slippage` (1%) of the liquidation mark. No market maker is contracted yet (open question 4), so that offer is not built. Then the fund's account, at the mark less `liquidation_discount` (2%), when it can carry the position on the current margin. `liquidation_fee` is 0.5% of the notional closed, capped at the account's remaining equity, paid to the fund. Runner-up: the fund first. The book gives the account a better price.

**Decision 16 (to confirm, 5b): auto-deleveraging.** When neither the book nor the fund takes a step, it is closed against the opposite positions of the series, in proportion to their unrealised profit at the mark (in proportion to their size when none is in profit), at the mark moved by `adl_price_adjustment` (0.1%) in their favour. No position is reduced past flat. Runner-up: Deribit's queue, which closes the most profitable and most leveraged account first and whole. The design says pro rata.

**Decision 17 (to confirm, 5b): the target and the open interest cap.** The target of a domain is the sum of the two largest uncovered losses of its accounts, each `max(0, stressed loss - equity)`, the stressed loss from the stress library. While `fund + tranche` is below the target, a trade that would raise the requirement above `fund + tranche` is refused with `OpenInterestCapReached`. Runner-up: a cap on contracts per series. It does not follow the resources that stand behind the venue.

## 2. Scope of 5a

### 2.1 The fund's account

`risk/default_fund.rs` holds the parameters, the tranche and the target of each domain and the waterfall records (`DefaultFundState`, an optional field of `RiskState`), and the two pure computations: `split_fee` and `cover_shortfall`. `risk/waterfall.rs` applies them to the accounts: `default_fund_account`, `is_default_fund_account`, `fund_reading`, `plan_fee_credit`, `contribute`, `resolve_default`. The endpoints are in `api/risk/default_fund.rs`.

The fund's account is refused as a party by `internal_execute_trade` (`TradeError::DefaultFundAccount`), by an account reassignment, as source or destination, and by both ends of a position transfer.

### 2.2 Fees

When the accounting of a settlement plan completes, `plan_fee_credit` shares `fee_usd + insurance_fee_usd` of the plan (decision 7): the fund's part to the fund's cash, the protocol's part to the tranche up to its size and to the Treasury beyond it. A tranche above its size (the target went down) gives the excess to the Treasury at the next credit. The fees are shared after the accounting, which may itself move the fund's cash once the fund holds positions (5b), and once (`SettlementPlan::fees_credited`): a plan that stops there is resumed with its fees still to share.

### 2.3 The waterfall

`resolve_default(account, domain, cause, now)`:

1. answers `NotInDefault` when equity is not negative, and `HoldsPositions` when the account still has a position in the domain (a position on a series the clearing does not know counts as one);
2. cancels the account's resting orders in the domain;
3. seizes the collateral (decision 4);
4. computes `cover_shortfall(shortfall, tranche, fund available, day profits)`: the tranche pays first, then the fund up to what it has above its own reservations, then each profitable account its share, rounded down and capped at its profit, and the rest is the fund's deficit;
5. writes every balance, appends the `WaterfallRecord` and the events (`DefaultCovered` for the account, `LossShared` for each account that shares).

Everything is computed, then written. The day's profits are read from the events that realise cash (`Settled`, `Redeemed`, and `LossShared` itself, so a share already paid lowers what is left to take).

### 2.4 Settlement

- `prepare_settlement_impl` no longer checks the aggregate of the domain. It refuses a plan when a position's account does not exist (`SettlementError::PositionWithoutAccount`), before anything changes.
- `apply_settlement_accounting_logic` stops with the same error, its cursor on that position, instead of passing over it.
- After the accounting and the fees, a second pass, batched like the first (`defaults_cursor`), runs `resolve_default` for each account of the plan. The plan is finalised when it completes.
- `settle_series` on a series the clearing never cached asks the registry for it. A series the registry knows is settled with no position, so its status reads as settled and later trades are refused; one it does not know answers `SeriesNotFound`. Nothing is written before the caller is authorized: the registry's copy tells the oracle source, and it is cached afterwards, when it pays out in USD.

### 2.5 The gate on short options

Unchanged (decision 11). The comment of `margin_engine_active` and the domain page say which phase switches it.

## 3. Parameters

| Parameter                             | Default | Bounds     | Applies at once when |
| ------------------------------------- | ------- | ---------- | -------------------- |
| `default_fund_fee_share`              | 20%     | 5% to 100% | it is raised         |
| `default_fund_fee_share_below_target` | 50%     | 5% to 100% | it is raised         |
| `protocol_tranche_ratio`              | 10%     | 5% to 50%  | it is raised         |

5b adds the parameters of re-margining and liquidation, with their bounds in `risk/params.rs`: `mm_ratio` 0.8 (0.5 to 1), `heartbeat_interval` 1 minute (10 seconds to 10 minutes), `liquidation_fee` 0.5% (0 to 5%), `liquidation_slippage` 1% (0.1% to 10%), `liquidation_discount` 2% (0 to 10%), `liquidation_step` 20% (5% to 100%), `adl_price_adjustment` 0.1% (0 to 1%). A higher `mm_ratio` or a shorter heartbeat, with nothing else changed, applies at once. The other five have no direction that is safe for everyone (a higher fee protects the fund and costs the account), so any change of them waits behind the timelock, as a money-market rate does.

## 4. Pull requests

1. **5a (this one).** Sections 2 and 5 to 8.
2. **5b.** The heartbeat that re-margins accounts in batches and publishes the Cover 2 target; the liquidation flag (a flagged account places and cancels no order) and the IM and MM checks; the liquidation step through the book, the takeover by the fund's account, the liquidation fee; auto-deleveraging; the open interest cap; the parameters of section 3; `resolve_default` called when liquidation closes an account's last position; PocketIC tests of a liquidation, a takeover by the fund and an auto-deleveraging.

5b needs 5a's code (the fund's account, the waterfall). Like every pull request it targets `main`: it is opened once 5a has landed there.

## 5. Files (5a)

| File                                                                    | Content                                                                                                          |
| ----------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------- |
| `src/clearing/src/risk/default_fund.rs`                                 | Parameters, state, `split_fee`, `cover_shortfall`, the records                                                   |
| `src/clearing/src/risk/waterfall.rs`                                    | The fund's account, `plan_fee_credit`, `contribute`, `resolve_default`                                           |
| `src/clearing/src/risk/{params,timelock,state,mod}.rs`                  | Bounds, `ChangeDefaultFundParams`, the optional state field                                                      |
| `src/clearing/src/api/risk/{default_fund,api,params,results}.rs`        | `set_default_fund_params`, `contribute_to_default_fund`, `get_default_fund`, `list_waterfall_records`            |
| `src/clearing/src/api/settlement/{api,errors}.rs`                       | Section 2.4                                                                                                      |
| `src/clearing/src/api/admin/{api,results}.rs`                           | `get_funds` without the insurance fund; refund of a saved insurance plan                                         |
| `src/clearing/src/trade/{service,novation}.rs`, `account/`              | The fund's account refused as a party                                                                            |
| `src/clearing/src/types/{event,plans,state}.rs`, `memory.rs`            | `DefaultCovered`, `LossShared`, `defaults_cursor`, `fees_credited`, the insurance fund's storage                 |
| `src/clearing/src/migrations/default_fund.rs`                           | Section 7                                                                                                        |
| `src/clearing/src/utils/{registry,amounts}.rs`                          | `get_series`, `fraction`                                                                                         |
| `src/clearing/tests/it/default_fund.rs`, `tests/it/utils/`              | The integration tests; `upgrade_clearing` and `rewrite_clearing_state` move from the option tests to the fixture |
| `docs/ai/{domain,patterns,reusability,migrations,testing,structure}.md` | The fund and the waterfall in the domain rules, the new shared pieces, the migration, the fixtures               |

## 6. Endpoints (5a)

- New: `set_default_fund_params` (risk administrator), `get_default_fund` and `list_waterfall_records` (public; a record names its accounts only to themselves and to a controller), `contribute_to_default_fund` (any account).
- Changed: `settle_series` (sections 2.4); `get_funds` returns the Treasury only; `SettlementError` loses `SolvencyViolation` and gains `PositionWithoutAccount` and `SeriesNotFound`; `TradeError`, `ReassignAccountError` and `TransferRejection` gain the refusal of the fund's account; `EventType` gains `DefaultCovered` and `LossShared`; `TimelockedAction` gains `ChangeDefaultFundParams`.

These are incompatible Candid changes: the commit carries the breaking-change marker.

## 7. Storage and upgrade

- `RiskState::default_fund`, `SettlementPlan::defaults_cursor` and `SettlementPlan::fees_credited` are optional, so an earlier blob decodes.
- `migrations/default_fund.rs`, once on restore: what `StableState::insurance_fund` holds in the internal asset moves to the cash of the fund's account, to the balance domain of each settlement plan that paid it in (`insurance_fee_usd` of the plans whose accounting is applied). A part no plan accounts for joins the Treasury, which is not kept per domain. The field is saved empty from then on, so a second run moves nothing.
- A settlement plan in flight at the upgrade is finished by the new rules: its fees are shared by decision 7 and its accounts pass through section 2.3.

## 8. Tests (5a)

Unit, pure (`risk/default_fund.rs`), against hand-computed figures: the fee split at, above and below target and with no target, the tranche filling and its excess, rounding; `cover_shortfall` layer by layer (tranche only, tranche and fund, shares in proportion and capped, the deficit, rounding left to the deficit, nothing to cover); parameters validated, raised at once and lowered through the timelock; a state saved before decodes.

Unit, with state (`risk/waterfall.rs`, `api/settlement/api.rs`): an account with collateral and negative equity is seized, covered and recorded; one that holds a position is left; one that is not negative is left; its orders are cancelled; the fund's account is never resolved; value is conserved across the accounts, the tranche and the Treasury; settlement with a losing account whose collateral lost value settles for the winner in full and covers the loser; a second run changes nothing; a position without an account stops the plan before and during the accounting; a contribution is checked like a withdrawal; a fee is credited to the fund, the tranche and the Treasury and repays a deficit first; the fund's account is refused by a trade and a transfer; a record names an account only to itself and to a controller.

Unit, upgrade (`migrations/default_fund.rs`): the insurance fund is shared by domain from the plans, the unexplained part joins the Treasury, a second run changes nothing.

Integration (PocketIC, `tests/it/default_fund.rs`):

- a settlement with a negative account through the waterfall: collateral deposited, a binary trade, the collateral's price lowered, the series settled; the winner is paid in full, the loser ends flat, the record shows each layer, the fund's reading matches;
- the same with a fund too small: the winner shares the rest and reads it in the history;
- a contribution raises the fund and is refused beyond the contributor's free equity;
- settling a series nobody traded records it; one the registry does not know answers `SeriesNotFound`;
- the parameters: raised at once, lowered through the timelock;
- an account that stays covered settles as before and feeds the fund;
- the fund's account is refused as a party to a matched trade and to a reassignment;
- an upgrade moves the insurance fund of a saved state to the fund's account, and a later upgrade changes nothing.

A liquidation, a takeover by the fund and an auto-deleveraging are tested with 5b, which builds them.

## 9. Deviations from the design

- **Two pull requests**, the fund before liquidation (section 4).
- **No contracted market makers** in the takeover order (decision 15): open question 4.
- **A deficit carried by the fund** after the last step (decision 5): the design stops at the accounts profitable on the day.
- **Trading fees**: the clearing charges none today, so only settlement fees, and in 5b the liquidation fee, feed the fund.
- **No daily variation margin** (section 10.3): on the current margin every trade already realises the profit and loss of the position at its price, and a position reserves its largest loss. Moving the mark into cash every day comes with the margin that reads marks, phase 6.
- **`Binary` and `Categorical` positions are not closed by the engine** (decision 14): they have no mark.

## 10. 5b as built

### 10.1 Scope

`risk/liquidation.rs` holds the parameters, what the engine keeps (`LiquidationState`, an optional field of `RiskState`: the accounts in liquidation, the pass in progress, the largest uncovered losses of the last complete pass, what the last beat did) and the rules as pure functions: `maintenance_margin`, `step_quantity`, `liquidation_fee`, `keep_largest`, `requirement`, `requirement_after`, `adl_allocation`. `risk/heartbeat.rs` applies them: `account_margin`, `remargin_batch`, `liquidation_step`, `run_liquidations`, the timer, and `check_open_interest_cap`.

- **Margin (decision 12).** `account_margin`: equity is cash plus collateral after haircut, `IM` what the account reserves in the domain, `MM = mm_ratio x IM` rounded down. An account is in liquidation when it reserves something and its equity is below `MM`; at `MM` exactly it is not.
- **The beat (decision 13).** A timer re-arms itself after `heartbeat_interval`, before the beat runs, so a beat that traps does not stop it. A beat re-margins the next 200 accounts of the pass; when an account is in liquidation it then asks the Exchange Rate Canister for every index once more and runs the steps, in a second message, on the marks that gives. Two beats never run at once: a beat holds an operation guard across that await, and one that comes due meanwhile is skipped and counted. A shorter `heartbeat_interval` applies at once: the beat already armed is cancelled and the next armed at the new interval, unless it was due sooner. A beat reports what it did, and the status the beats it skipped (`get_liquidation_status`).
- **Measured.** One beat at the decided limits, 200 accounts each with a position to stress and 20 steps each taken over by the fund, used **21,397,179 instructions** for its two messages on PocketIC (`a_beat_at_its_limits_stays_within_its_instruction_budget`), about 1% of the 2 billion from which a beat starts no new step. The limits are not what binds; a wider measurement, with options and a deep book, is the deliverable of phase 6.
- **The flag (decision 14).** Flagging cancels the account's resting orders in the domain. While flagged it places, fills and cancels no order (`TradeError::AccountInLiquidation`). A beat or a step that finds it back at `MM` releases it. Above `MM` and below `IM` it can only trade into cover, by the post-trade margin rule every trade already passes.
- **The step (decision 14).** The position that reserves most among those with a liquidation mark and not held by a position transfer. Its size is `liquidation_step` of the position, rounded up, or the fewest contracts whose closure at the mark restores `MM`, found by bisection on a preview of the closure. A trade marks the whole position to its price, as every trade does on the current margin, so a closure below the mark costs the account that difference on all its contracts; the preview is at the mark, and a step that falls short is followed by another on the next beat.
- **Who takes it (decision 15).** Resting orders on the other side within `liquidation_slippage` of the mark, best price first, each at its own price; an order whose maker cannot carry the fill is passed over, and so is one that a gate of any fill refuses: the series' trading window, the maker's trading rules, and `check_trade_gates` for the maker and the account (the fund's account, a position transfer, short options, deleveraging-only, the open interest cap). The order stays on the book. Then the fund's account at the mark less `liquidation_discount`, when it passes the post-trade margin rule. The closed side is accepted because it only reduces a position (`LegCover::Reducing`), whatever its equity. The fee is charged once per step, on the notional closed at the mark.
- **Auto-deleveraging (decision 16).** What is left is closed against the opposite positions of the series by `adl_allocation`, at the mark moved by `adl_price_adjustment` in their favour. Both sides only reduce.
- **After a step.** A `Liquidated` event for the account, with the contracts closed and the mark. An account left with negative equity goes to `resolve_default` (cause `Liquidation`), which takes it once it holds no position.
- **Re-margining and the waterfall.** A beat also sends an account with negative equity to `resolve_default` (cause `Remargining`): an account that holds nothing and whose collateral lost value is taken there, without waiting for a settlement.
- **The target (decision 17).** Each account's uncovered loss is its stressed loss (`Stresser`) above its equity, rounded up; an account with negative equity already owes that much, so its debt counts on top of its stressed loss. An account the waterfall takes in the same beat ends flat and counts zero. The positions stressed are `Linear` positions and short options: a long option is paid for and owes nothing, and `Binary` and `Categorical` positions reserve their largest loss. The pass keeps the four largest per domain; when it has read every account it publishes the sum of the two largest, or no answer when an account's stressed loss had none.
- **The open interest cap (decision 17).** The last of the gates of `check_trade_gates`, which every trade a party asks for passes (`execute_trade_impl`) and so does every resting order a liquidation step fills. For each party whose position changes on a `Linear`, `Call` or `Put` series, the uncovered loss is computed with the position as it is and as the trade would leave it, against the equity the account has now. When it rises for any party, the requirement is recomputed from the largest uncovered losses of the last pass with the new figure of every party whose position changes, so a party whose figure falls no longer counts with its old one, and the trade is refused with `OpenInterestCapReached` when it exceeds the fund plus the tranche. This holds at or above target too: a trade never leaves more than what stands behind the venue.

### 10.2 How two decisions are applied

- **Decision 8, on the cap.** A party whose stressed loss has no answer (its underlying has no scenario, a position has no mark) cannot be shown to raise the requirement, so the cap does not refuse its trade; the pass then publishes no target for the domain, and the fund counts as below target. Refusing instead would close every `Linear` series whose underlying has no stress scenario yet.
- **Decision 5, with the cause `Remargining`.** No series caused that waterfall, so its events carry an empty series id and name no balance domain; a share of a loss paid under it is not deducted from the profit of the day that a later waterfall reads. The cap of a share at the payer's equity holds whatever the cause.

### 10.3 Endpoints and storage

- New: `set_liquidation_params` (risk administrator; a shorter heartbeat re-arms the beat at once, here and when a pending change executes), `get_liquidation_status` (public, names no account; with the beats skipped because the one before was still running), `get_account_margin` (the caller's own).
- Changed: `TradeError` gains `AccountInLiquidation` and `OpenInterestCapReached`; `WaterfallCause` gains `Liquidation` and `Remargining`; the pending actions gain `ChangeLiquidationParams`. `submit_limit_order`, `submit_market_order` and `cancel_limit_order` refuse an account in liquidation; every trade passes the cap.
- `RiskState::liquidation` is optional, so an earlier blob decodes. Nothing is migrated.

### 10.4 Tests

Unit, pure (`risk/liquidation.rs`): maintenance, the step, the fee and its cap, the shifted mark and its price, the largest losses and the requirement before and after a trade, the three shapes of an auto-deleveraging, the bounds, what applies at once and what waits. Unit, with state (`risk/heartbeat.rs`): margin at and around maintenance; a beat that flags, cancels orders and releases; a step through the book then the fund, with every figure; the far order left resting and the history; auto-deleveraging; a closed-out account through the waterfall; a position without a mark; the target of a pass, a pass over two beats, a flat account at re-margining; the cap refusing, passing with a fund and leaving alone what does not raise the requirement; a debt counted on top of the stressed loss; the cap taking the new figure of a party whose loss falls; a resting order passed over when the cap or the deleveraging-only gate refuses its fill; a beat skipped and counted while another runs; no step started at the instruction budget.

Integration (PocketIC, `tests/it/liquidation.rs`): a liquidation through the book then the fund; an auto-deleveraging; a liquidation over two beats, with an order refused in between and the target published; the cap refusing a trade and accepting it once the fund stands behind it; a resting order the cap refuses left on the book while the fund takes the step; a shorter heartbeat applied at once; a beat at its limits and its instruction count.

### 10.5 Left for later phases

- A matched trade submitted by a venue for an account in liquidation is not refused by the flag; one that grows a position is refused by the margin rule.
- The fund's account holds what it took over until the series settles or a later liquidation closes against it; selling it down through the book is not built.
- The cap reads the equity an account has before the trade; the equity after it is the pre-trade check of phase 6.
