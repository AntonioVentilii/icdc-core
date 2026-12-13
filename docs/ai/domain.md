# Domain rules

The economic rules every change to the clearing must keep. The full design is [`NEW_ARCHITECTURE.md`](../../NEW_ARCHITECTURE.md); the flows are drawn in [`docs/architecture/flows.md`](../architecture/flows.md); how these rules turn into code is in [`patterns.md`](patterns.md).

## 1. Atomicity in trading and settlement

Every operation that affects balances, positions or margin follows a strict two-phase pattern inside the canister:

1. **Validation.** Run every check (solvency, permissions, inputs) and compute every delta and target state. Nothing is mutated. If a check fails, return the error at once.
2. **Mutation.** Apply all the computed changes, emit the events, insert the history records.

Never perform an `await` between validation and mutation if that can leave the system inconsistent. If a complex operation fails, no part of the state changes.

## 2. Settlement

- **One accounting unit.** All economic truth is settled in USD, the internal `vUSD` unit (`USD_DECIMALS` in `src/shared/src/constants.rs`).
- **Mark to market.** A trade executes at the current price, and the PnL from the previous price is realised into the cash balance at once.
- **Payoff valuation.** Settlement updates internal balances, never physical assets. Assets move only on deposit and withdrawal.
- **Expiry flow.** The series expires, the oracle provides the result, the clearing computes the payoff, closes the positions and realises the PnL in USD.
- **A series settles for everyone.** One account's state never stops a settlement. An account the settlement leaves with negative equity goes through the default waterfall (section 5d), and the fees of the settlement are shared with the default fund before that.
- **A position has an account.** A plan is not built when a position's account is missing, and stops on that position if it goes missing later (`SettlementError::PositionWithoutAccount`): it is never passed over.
- **A series nobody traded here settles with no position.** `settle_series` reads it from the registry, so its status says settled and it no longer trades; a series the registry does not know answers `SeriesNotFound`. The read only tells who may settle it: the series is cached once the caller is authorized (`authorize_settlement`), and only when it pays out in USD (`ensure_usd_payout`, the check of the trade path).

## 3. Assets: the vault model

- **No swaps.** The clearing never swaps or bridges assets. It holds, values and transfers the collateral users deposited.
- **Vault-backed accounting.** Internal USD balances are claims on the total value of the assets in the vault.
- **Deterministic withdrawals.** Withdrawals are paid in available vault assets by a stable-first waterfall.

## 4. The internal USD ledger (vUSD)

`vUSD` is an ICRC "ghost" token used for internal accounting.

- **Not collateral.** Users do not deposit `vUSD`; they deposit supported collateral (ICP, BTC, USDC).
- **Realised PnL and cash.** `vUSD` is the user's realised PnL and cash claim. The cash balance does not decrease when a position opens or a limit order rests: the collateral is locked in `reserved_margin_usd`, and available margin is `equity - reserved`.
- **Realisation.** A trade realises PnL into the `vUSD` balance by comparing the previous cost basis to the value at the trade price.
- **Withdrawal.** `withdraw_collateral` debits the user's balance of the requested collateral asset, after checking that the balance covers it and that equity stays above reserved margin, and transfers that asset (`src/clearing/src/api/collateral/api.rs:171`). A withdrawal id stays bound to its asset and amount, so a retry repeats the original request, and so does a deposit id. The debit comes back only when the transfer is proven not to have happened: the ledger refused the only attempt, or it called the transfer too old and its history does not hold it. When an attempt's outcome is unknown the amount stays reserved until the ledger's history settles it, and the withdrawal then ends with its plan removed or paid (see [`patterns.md`](patterns.md#plan-execute-finalise)). A withdrawal refused before its transfer leaves no plan. The internal asset itself can be neither deposited nor withdrawn (`:58`, `:188`). Burning `vUSD` against vault assets is the design in [`NEW_ARCHITECTURE.md`](../../NEW_ARCHITECTURE.md), not what the code does today.
- The clearing canister must be a controller of the `vUSD` ledger (`scripts/init.clearing.sh` adds it). Verified properties: [`internal_ledger_verification.md`](internal_ledger_verification.md).

## 5. Positions stay inside the clearing

ICDC is a Central Counterparty: positions are internal, never tokenised, so the clearing can net portfolios and compute margin across them. Positions move between clearings only through the controlled novation flow below. Background: the CCP section of [`README.md`](../../README.md).

**Novation between clearings** ([`docs/plans/position-novation-implementation.md`](../plans/position-novation-implementation.md)):

- **A transfer moves legs of one series and outcome that net to zero**, so the book they leave and the book they join both still balance and no clearing owes another anything (`validate_legs` in `src/clearing/src/trade/novation.rs`). A single leg does not move.
- **The margin goes with the position.** Every leg leaves the source and enters the destination at one valuation price, as a trade at that price would close it on one and open it on the other: the profit or loss up to that price is realised on the source and the margin there is released when the transfer commits; the destination reserves the margin at that price after checking that the account's equity after the transfer covers it (`ensure_post_trade_margin`, the rule of a trade), and refuses the whole transfer otherwise.
- **The destination decides, once.** The source prepares (`start_position_transfer`, controller only), offers the legs with a direct call (`accept_position_transfer`, answered only to a clearing the registry lists) and follows the answer the destination keeps: `Committed` or `Aborted`. While the answer is unknown the transfer stays `Prepared` and the source asks again; it never frees the legs on its own word (`abort_position_transfer` and the offer's deadline both go through the destination's `cancel_position_transfer`).
- **A leg does not leave while its account has an order resting on the series and outcome** (`TransferRejection::RestingOrdersExist`): the orders are cancelled first.
- **A prepared leg stays in the book, held.** Its position does not trade, take a new order, mint, redeem, change owner or domain, and its series does not settle on the source, until the transfer commits or aborts (`ensure_position_free`, `TradeError::PositionInTransfer`, `SettlementError::PositionTransferPending`).

## 5a. Deleveraging-only mode

When the price index of an underlying has had a value and is stale (`RiskState::is_deleveraging_only`, `src/clearing/src/risk/prices.rs`), risk may only shrink: a trade or a limit order that grows a position on a series of that underlying is rejected with `TradeError::DeleveragingOnly` (`check_deleveraging_only` in `src/clearing/src/trade/rules.rs`, called by `execute_trade_impl` and `submit_limit_order`), and a new withdrawal by an account holding collateral priced by that index or a position on such a series is rejected with `WithdrawCollateralError::DeleveragingOnly`. Reducing and closing stay open, a withdrawal already holding a reservation is still paid out, and Binary and Categorical series are never gated. Design: section 5.4 of [`docs/risk/margin-model.md`](../risk/margin-model.md).

## 5b. Marks

The mark of a series is its price for margin, profit and loss, and liquidation (`Marker` in `src/clearing/src/risk/marks.rs`, read through `get_marks`). It is computed when asked and never stored. `Linear`: the carry-adjusted forward `F = S x (1 + (r_USD - r_base) x T)`, or the mid of the book within `mark_band` of it once the book is liquid; its liquidation mark is `F x (1 + the average of the observed basis)`. `Call` and `Put`: Black-76 on `F`, discounted at the USD rate, with the floored volatility over volatility time, or with the volatility the book implies when both quotes lie within `iv_band` of it. Binary and Categorical series have no mark. Every mark says whether it comes from the model or from the book.

**Only liquidation and the stressed loss consume a mark.** A liquidation step is priced from the liquidation mark, and the Cover 2 target from the stressed loss of marked positions (section 5e). Equity is still cash plus collateral, margin is still full collateral, and settlement still uses the oracle fixing. Do not read a mark into equity, margin or a withdrawal before the phase that is planned for it (liquidation: phase 5, margin: phase 6, with section 5.3 of the design, which keeps gains on a model mark from being withdrawn). Design: section 5.2 of [`docs/risk/margin-model.md`](../risk/margin-model.md); plan: [`docs/plans/margin-phase-3-implementation.md`](../plans/margin-phase-3-implementation.md).

## 5c. Options

`Call` and `Put` follow the margin model ([`docs/plans/margin-options-implementation.md`](../plans/margin-options-implementation.md), design phase 3):

- **The buyer pays the premium to the seller when the trade executes**, in the cash balance of the series' balance domain: one figure (`get_trade_premium` in `src/clearing/src/payoffs/mod.rs`), down for the buyer and up for the seller, in the message that changes the two positions. A resting buy order blocks that premium until it fills or is cancelled (`get_order_reserve`).
- **An option reserves nothing per position.** A long is paid for. A short is margined on the whole account by liquidation and risk-based initial margin (design phases 5 and 6), and nothing stands in for them.
- **Until both run, a short option can only shrink.** Phase 5 builds the default fund and liquidation on the current margin, under which a short option reserves nothing, so the gate stays shut until phase 6 brings the margin that sizes one. A trade, an order or a position transfer (on the clearing it leaves, `start_position_transfer`, and on the one that accepts it) that would leave a `Call` or `Put` position more short than it was is refused with `TradeError::ShortOptionRequiresMarginEngine` (`check_short_option` in `src/clearing/src/trade/rules.rs`). The condition is one function, `margin_engine_active` in `src/clearing/src/risk/mod.rs`: the phases that build the engine switch it on there, and nowhere else.
- **At settlement the long receives the payoff and the short pays it** (`get_settlement_value` is signed), so the two legs of a contract sum to zero. Settlement fees are a share of what a position receives, so a short option pays none.
- **A long option is not counted in equity** until the margin engine consumes marks (phase 6): see 5b.

## 5d. The default fund and the default waterfall

Design: section 10.5 of [`docs/risk/margin-model.md`](../risk/margin-model.md); plan: [`docs/plans/margin-liquidation-implementation.md`](../plans/margin-liquidation-implementation.md).

- **The default fund of a balance domain is the cash of one account, owned by the clearing canister itself** (`default_fund_account` in `src/clearing/src/risk/waterfall.rs`). Its size is that account's equity above what its own positions reserve (`fund_reading`); below zero, the difference is its deficit. No caller is that principal, and every path where one principal names another's account refuses it (`is_default_fund_account`: a matched trade, a reassignment, both ends of a position transfer). Nobody withdraws from it, and its money never reaches a ledger.
- **Fees are shared, never credited to one side by hand.** `plan_fee_credit` shares a fee by `split_fee` (`src/clearing/src/risk/default_fund.rs`): `fee_share` to the fund while fund plus tranche is at or above the Cover 2 target, `fee_share_below_target` otherwise; the protocol's part fills the protocol tranche of the domain up to `protocol_tranche_ratio x target`, then goes to the Treasury.
- **A target with no answer means below target.** Until the target of a domain is published, the higher share applies and the protocol's part goes to the tranche. Never read a missing target as zero.
- **An account goes through the waterfall when its equity in a balance domain is negative and it holds no position there** (`resolve_default`). In order: its resting orders are cancelled; its collateral moves in kind to the fund's account, which pays its value after the haircut; the protocol tranche pays; the fund pays out of what it holds; the accounts profitable on the UTC day (the cash their `Settled`, `Redeemed` and `LossShared` events carry, `EventType::carries_cash`) pay in proportion to that profit, counted up to the equity they hold, so no share exceeds the profit or leaves its payer negative; the rest is the fund's deficit, repaid by its income. The account ends flat, with no collateral and no debt.
- **Every pass is recorded and public** (`WaterfallRecord`, `list_waterfall_records`, `DefaultCovered` and `LossShared` events); a record names an account only to itself and to a controller.
- **The waterfall moves value and never changes it.** The cash of the accounts, the tranches and the Treasury add up to the same figure before and after.
- **Anyone contributes, one way** (`contribute_to_default_fund`): cash moves to the fund's account under the check of a withdrawal.
- **An account that still holds positions is closed by liquidation first** (section 5e); the waterfall takes it when it holds none.

## 5e. Margin, liquidation and the open interest cap

Design: sections 3, 10.3 to 10.5 of [`docs/risk/margin-model.md`](../risk/margin-model.md); plan: section 10 of [`docs/plans/margin-liquidation-implementation.md`](../plans/margin-liquidation-implementation.md). Rules in `src/clearing/src/risk/liquidation.rs`, applied by `src/clearing/src/risk/heartbeat.rs`.

- **On the current margin** the initial margin of an account in a balance domain is what its positions and resting orders reserve, its maintenance margin is `mm_ratio` of it, and its equity is cash plus collateral after haircut (`account_margin`). Unrealised profit does not enter equity before phase 6.
- **A heartbeat re-margins the accounts in batches** (`remargin_batch`) and, when a pass over all of them completes, publishes the Cover 2 target of each balance domain: the sum of the two largest uncovered stressed losses, or no answer when one had none. An account's uncovered loss is its stressed loss above its equity; an account with negative equity counts its debt on top.
- **An account whose equity is below its maintenance margin is in liquidation.** Its resting orders in the domain are cancelled, and it places, fills and cancels none (`ensure_not_in_liquidation`, `TradeError::AccountInLiquidation`) until it is back at maintenance.
- **One step a beat** (`liquidation_step`): part of the position that reserves most among those with a liquidation mark, offered to the book within `liquidation_slippage` of the mark (an order whose fill a gate of any fill refuses, `check_trade_gates`, is passed over and stays on the book), then to the default fund's account at the mark less `liquidation_discount`, then closed against the opposite positions of the series (auto-deleveraging, never past flat). The liquidation fee goes to the fund. `Binary` and `Categorical` positions have no mark and are not closed by the engine.
- **Only the clearing closes a position without the margin check**, and only towards zero (`LegCover::Reducing`, `apply_trade_covered`). Every trade a party asks for goes through `execute_trade_impl` and its gates.
- **The open interest cap** (`check_open_interest_cap`, one of the gates of `check_trade_gates`): a trade, or a fill of a resting order by a liquidation step, that would raise the Cover 2 requirement of its balance domain above the default fund plus the protocol tranche is refused with `TradeError::OpenInterestCapReached`. The requirement after the trade takes the new figure of every party whose position changes, so a party whose uncovered loss falls no longer counts with its old one.
- **The mark is read for liquidation, and for nothing else yet** (section 5b).

## 6. Invariants

Assert these in tests (see [`testing.md`](testing.md)) and never break them in code:

- **Solvency:** `equity_usd >= reserved_margin_usd` for every account after an action it takes. A price can carry an account below it between two actions; one that ends negative with no position is taken by the default waterfall (section 5d).
- **Reserved margin adds up:** what an account reserves in a balance domain equals the sum of what its positions in that domain reserve plus what its resting orders there block. A complete set of a categorical series reserves one unit per set, split across its outcome positions so that they add up to it exactly (`split_exactly`; the first outcome takes what does not divide evenly).
- **Amounts fit or the action is refused:** every amount and quantity is computed with checked arithmetic ([`patterns.md`](patterns.md#amounts)). An order, a trade, a mint or a redemption carries at most `MAX_ORDER_QTY` contracts (`TradeError::QuantityExceedsMaximum`); a figure that does not fit is refused with the `MathOverflow` of the path, and nothing changes.
- **Conservation of value:** `total_vault_assets == sum(user_balances)`.
- **Atomicity:** a failed operation leaves no partial state.

## 7. Consumer independence

- **Generic.** Logic is generic and hard to misuse. No tactical choice that depends on one consumer (such as Vici).
- **Venue neutral.** The clearing accepts valid fills and manages collateral; it does not take a venue's side.
- **Pluggable.** Design so third-party venues can connect to the clearing later.
- **Venue rules are data, not code.** A venue that needs limits beyond margin sets them as its engine's `TradingRules` in the registry (order size bounds, a share cost floor), off unless set. The registry copies them into each series the engine creates, so a listed series keeps its rules and the clearing reads them without a call. They only refuse orders that open exposure on `Binary` and `Categorical` series; they never change a payout, so settlement stays zero-sum. A resting order admitted without them (it only reduced the maker's position) is checked again on each fill against the maker's position at that moment.
