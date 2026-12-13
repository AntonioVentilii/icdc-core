# Implementation plan: liquidation and the default fund, on the current margin

Design phase 5 of [`docs/risk/margin-model.md`](../risk/margin-model.md) (section 15): "Liquidation and default fund, on the current margin. Heartbeat re-margining, IM and MM checks, incremental liquidation, default-fund takeover, waterfall with auto-deleveraging, open interest cap; settlement routed through the waterfall." It builds on the plans before it: [`margin-phase-1-implementation.md`](margin-phase-1-implementation.md) (roles, bounds, the timelock), [`margin-phase-2-implementation.md`](margin-phase-2-implementation.md) and [`margin-phase-3-implementation.md`](margin-phase-3-implementation.md) (the index and the marks), [`margin-options-implementation.md`](margin-options-implementation.md) (options and the gate on short options), [`margin-stress-implementation.md`](margin-stress-implementation.md) (the stress library), [`checked-amounts-implementation.md`](checked-amounts-implementation.md), [`ledger-transfer-reconciliation-implementation.md`](ledger-transfer-reconciliation-implementation.md) and [`position-novation-implementation.md`](position-novation-implementation.md).

**Status.** Proposed. The decisions of section 1.2 are to confirm.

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

**Decision 13 (to confirm, 5b): the heartbeat.** `heartbeat_interval` 1 minute (bounds 10 seconds to 10 minutes; shortening applies at once). A beat re-margins 200 accounts from a cursor, most recently flagged first, and runs one liquidation step for at most 20 accounts, the furthest below MM first. It starts no new step once the message has used 2 billion instructions. The measured budget is the deliverable of phase 6. Runner-up: every account on every beat. It does not fit a message once accounts are many.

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

5b adds `mm_ratio`, `heartbeat_interval`, `liquidation_fee`, `liquidation_slippage`, `liquidation_discount`, `liquidation_step` and `adl_price_adjustment`, each with bounds and the same rule: the direction that adds protection applies at once, the other waits.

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
