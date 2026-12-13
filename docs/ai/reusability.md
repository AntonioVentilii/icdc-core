# Reusability catalog

What already exists in `icdc-core`. Search here and in the code before writing a type, a helper, a constant, a guard or a fixture (rule 4 of the standard); when you add something others could use, add its line here in the same PR.

## Shared crate (`src/shared/src/`)

### Constants (`constants.rs`)

- `KIB`, `MIB`, `GIB`: byte sizes.
- `SECOND_NS`, `MINUTE_NS`, `HOUR_NS`, `DAY_NS`, `MONTH_NS`: durations in nanoseconds. Never write `1_000_000_000` by hand.
- `USD_DECIMALS`: decimals of internal USD accounting (4).
- `BPS_BASE`, `DEFAULT_INSURANCE_FEE_RATIO`, `DEFAULT_PROTOCOL_FEE_RATIO`: basis points and default fees.
- `MAX_SERIES_TITLE_LEN`, `MAX_SERIES_DESCRIPTION_LEN`, `MAX_SERIES_RESOLUTION_CLAUSE_LEN`, `MAX_LOCALE_LEN`, `MAX_REWARD_TITLE_LEN`, `MAX_REWARD_DESCRIPTION_LEN`, `MAX_ICON_URL_LEN`: input length limits.
- `DEFAULT_LOCALE`, `DEFAULT_SOCIAL_MAX_PER_HOUR`, `DEFAULT_SOCIAL_MAX_PER_USER`, `MAX_FORKS_PER_SOURCE_PER_USER`: defaults and rate limits.

### Types (`types/`, all re-exported from `shared::types`)

- `series.rs`: `Series` (with `generate_id`, `status`, `is_tradeable_at`, `has_resolvable_payoff`), `SeriesId`, `OutcomeId`, `Outcome`, `PayoffType`, `SettlementInput`, `SeriesStatus`, `SeriesError`, `AddSeriesParams`, `ForkSeriesParams`, `UpdateSeriesMetadataParams`, `AddSeriesResult`, `UpdateSeriesResult`, `SeriesPage`, `SocialLimits`, `is_valid_locale`.
- `series.rs`: `PaginationParams::apply` (cursor pagination over any series iterator) and `ListSeriesParams` with `matches`, `matches_expiry`, `matches_tradeable_now`, `matches_due`, `matches_time`. Reuse them for every list endpoint.
- `result.rs`: `impl_from_result!` (exported as `shared::impl_from_result`), the `From<Result<T, E>>` impl of an `Ok`/`Err` result enum.
- `price.rs`: `Price` (value plus decimals). `decimal.rs`: `DecimalValue`.
- `payout.rs`: `PayoutUnit` (`usd()`, `to_asset`), `FiatUnit`, `NonMonetaryUnit`, `SocialReward` (`validate`).
- `domain.rs`: `BalanceDomain`, `AllowedBalanceDomains` (validated, non-empty), `DomainPolicy`.
- `collateral.rs`: `AssetId`, `CollateralAssetConfig`, `CollateralAssetInfo`, `AssetMetrics`.
- `asset/`: `Asset` (`as_icrc`, `as_evm`), `AssetError` (`moved_nothing`: only a decoded ledger rejection proves a transfer moved nothing; `is_expired`: the ledger called the transfer too old, `TransferExpired`; `LedgerHistoryUnsupported`: no transfer is sent on a ledger whose history cannot be read), EVM types `Chain`, `ChainId`, `NativeEvmAsset`, `ErcToken`, `EvmAssetRef`.
- `description.rs`: `Description` (`plain`, `markdown`, `all`). `resolution.rs`: `Resolution::new`.
- `engine.rs`: `Engine`, `EngineId`, `EngineRole`, `RoleGrant`, their params, `EngineError`, `EngineResult`, `RegisterEngineResult`.
- `trading_rules.rs`: `TradingRules` (`validate`), `OrderSizeRule`, `TradingRulesError`, `MAX_SHARE_COST_DECIMALS`: an engine's admission rules for opening orders, copied into each `Series` it creates.
- `groups.rs`: `Group`, `GroupId`, `TradingAccess`, their params, `GroupError`, `GroupResult`, `CreateGroupResult`.
- `oracle.rs`: `Oracle`, `OracleMetadata`, their params, `OracleError`, `OracleResult`.
- `minter.rs`: minter `Config`, `MinterArg`, `UpgradeArg`, `MintParams` (with its `request_key` and `created_at_time_ns`), `MintRequest`, `MAX_MINT_REQUEST_KEY_BYTES`, `MINT_REQUEST_RETENTION_NS`, `MINT_CREATED_AT_DRIFT_NS`, `MintResult`, `ConfigResult`.
- `status.rs`: `CanisterStatus`.

### Guards (`guards.rs`)

- `caller_is_not_anonymous`, `caller_is_controller`: the endpoint guards every canister uses. Each canister's `guards.rs` re-exports them.

### Migrations (`migrations/mod.rs`)

- `LegacySeries`, `upgrade_series`, `resolution_from_description`, `NO_RESOLUTION_PLACEHOLDER`: the shared series backfill both canisters apply in `restore_state`.

## Clearing (`src/clearing/src/`)

### Helpers (`utils/`)

- `amounts.rs`: checked arithmetic on amounts and quantities, each returning `AmountOverflow`: `add`, `mul`, `sum`, `add_signed`, `sub_signed`, `signed`, `pow10`, `notional` (quantity times unit value, fitting a signed amount), `apply_reserved_delta` (a reservation after a signed change; a release stops at zero), `split_exactly` (shares that add up to the amount, the first taking the remainder), `fraction` (a share of an amount, `amount x numerator / denominator` rounded down), `collateral_value` and `CollateralValue` (a balance of a collateral asset in USD, before and after its haircut: the one valuation equity, the account view and withdrawals use).
- `account.rs`: `derive_user_subaccount_for_canister` (the one subaccount derivation; `derive_user_subaccount` for the current canister).
- `traits.rs`: `ClearingAccountExt` on `User` (`clearing_subaccount`, `clearing_account`).
- `registry.rs`: `is_oracle_authorized`, `is_trading_authorized` (bounded calls to the registry), `get_series` (a series as the registry holds it, or `None`).
- `series.rs`: `ensure_series_registered` (cache or fetch a series and apply the trading-window gates), `SeriesAccess`, `assert_series_started`, `assert_series_not_expired`, `assert_series_not_settled`, `ensure_usd_payout` (a series from the registry pays out in USD, asked before it is cached or settled).
- `system.rs`: `now_ns`, `canister_id`, `instructions_used` (all safe off-chain), `RESUME_STAGGER_STEP` (the gap between timers that re-drive several plans).
- `operation_guard.rs`: `OperationGuard` (`acquire`, released on drop), `OperationKey`, `OperationInProgress`: serialises calls on the same key across awaits.
- `vusd.rs`: `is_internal_ledger`, `is_internal_asset`, `get_internal_asset_id`.

### Domain logic

- `trade/service.rs`: `internal_execute_trade`, `execute_trade_impl` (the trade mutation), `check_payoff_bound` (a price is at most what one contract can pay: the one place that bound is written, for a limit order and, through `ensure_price_within_payoff_bound`, for a trade and a position transfer); `trade/orders.rs`: `cancel_resting_orders` (takes matching limit orders off the book and releases their reserved margin; every cancellation path uses it); `trade/types.rs`: `ExecuteTradeParams`; `trade/rules.rs`: `check_trading_rules` (an order against the series' `TradingRules`, reading the caller's position; returns whether the rules applied, which a limit order keeps as `vetted_by_rules`; called by the limit, market and matched-trade paths) and its pure core `check_order_against_rules`; `check_deleveraging_only` (rejects a change of position that grows exposure on a series whose index is stale); `check_short_option` (rejects a change of position that opens or grows a short `Call` or `Put` while `risk::margin_engine_active()` says the margin engine is not running); `check_quantity` and `MAX_ORDER_QTY` (the quantity of an order, a trade, a mint or a redemption: positive and at most the maximum). The four return distinct error types in `types/trade.rs`, each converted separately into `TradeError`: `check_trading_rules` a `TradingRuleViolation`, `check_deleveraging_only` a `DeleveragingOnly`, `check_short_option` a `ShortOptionNeedsMarginEngine`, `check_quantity` a `QuantityOutOfRange`.
- `account/service.rs`: `AccountService::build_account_state_response`.
- `account/reassignment.rs`: `ReassignmentGuard` (`acquire`, `revalidate`), `ReassignmentMark`, `ReassignmentConflict`, `reassign_account`.
- `payoffs/mod.rs`: `get_unit_payoff`, `get_settlement_value` (signed: what a position receives at settlement, or pays), `get_required_margin`, `get_trade_premium` (what the buyer of an option pays the seller), `get_order_reserve` (what a resting order blocks: its margin plus the premium of a buy), `PayoffError`; `payoffs/fees.rs`: `calculate_settlement_fee`; `PayoffError` converts into `TradeError` and `SettlementError`, so call sites use `?`; `payoffs/utils.rs`: `scale_price` (a price from one precision to another, checked: the only scaling function); `payoffs/types.rs`: `RoundingMode`.
- `assets/asset/handler.rs`: `get_handler`, `AssetHandler` (`balance_of`, `transfer`, `transfer_from`, `get_fee`; for a plan's transfer `send`, `find`, `probe_expired`); `assets/asset/params.rs`: `PlannedTransfer`; `assets/icrc/handler.rs`: `IcrcHandler` (also `get_symbol`, `get_decimals`, `get_metadata`), `IcrcMetadata`; `assets/evm/`: `EvmHandler`, the EVM RPC client.
- `assets/reconcile.rs`: `drive_transfer` (one pass on a plan's transfer: search the ledger's history for an attempt with an unknown outcome, then send), `reconcile_transfer` (the same without ever sending), `TransferOutcome`, `TransferRoute`. Every plan that asks a ledger for a transfer goes through them. `assets/icrc/history.rs`: `resolve_history` (how a ledger's history is read, from what the ledger offers: `LedgerHistory::Icrc3` or `IcpQueryBlocks`), `find_transfer` (one transfer in a ledger's block log, archives included), `TransferIdentity`, `HistoryScan`; the readers are `history/icrc3.rs` and `history/icp.rs`. A new kind of ledger is a new reader there, not a branch in an endpoint.
- `api/trade/api.rs`: `validate_no_arbitrage`, `mint_complete_set_logic`, `redeem_complete_set_logic`, `submit_market_order_impl`.
- `trade/novation.rs`: the two ends of a position transfer between clearings (`prepare_transfer`, `commit_transfer`, `abort_transfer` on the clearing the legs leave; `accept_transfer`, `cancel_transfer` on the one they join), `validate_legs`, and the holds every path that changes a position asks about: `ensure_position_free`, `position_lock`, `series_lock`, `has_position_in_transfer`. `api/trade/transfers.rs`: `resume_pending_transfers`, `start_transfer_heartbeat`.
- `utils/registry.rs`: `is_oracle_authorized`, `is_trading_authorized`, `is_clearing` (one call-and-decode body, `ask_registry`).
- `risk/mod.rs`: `margin_engine_active` (whether liquidation and risk-based initial margin run: the one place that says so).
- `migrations/options.rs`: `move_options_to_margin_model` (the one-shot step of `restore_state` that closes option positions and orders written before options followed the margin model). `migrations/default_fund.rs`: `move_insurance_fund_to_default_fund` (the one-shot step that moves the insurance fund of a saved state to the default fund's account, by balance domain).
- `risk/fixed.rs`: `Fixed` (`checked_add`, `checked_sub`, `checked_mul`, `checked_div`, `checked_div_int`, `checked_abs`, `ln`, `exp`, `sqrt`, `from_ratio`, `from_decimal`, `from_scaled` for a signed decimal), `FixedError`; `risk/normal.rs`: `norm_cdf`, `norm_pdf` (the standard normal distribution and density); `risk/black76.rs`: `Black76` (`new`, `price`, `vega`, `intrinsic`, `implied_stdev`: a European option on a forward and the volatility a price implies, with volatility given as the total standard deviation `sigma x sqrt(time)`), `OptionKind`, `Black76Error`, `MAX_STDEV`; `risk/marks.rs`: `Marker` (`mark`: the mark of a series, or the `MarkError` that says why it has none), `Mark`, `MarkSource`, `MarkParams` (`validate`, `tightens`), `MarkState`, `BasisAverage` (`advance`), `Book` (`by_series`, `impact`: the impact price of each side of a series' resting orders), `ImpactQuotes`, `forward`, `discount`, `years_to`, `observed_basis`, `option_mark`, `RiskState::mark_params`, `set_money_market_rate`, `set_mark_params`, `update_basis_averages`; `risk/volatility.rs`: `volatility_time_until` (volatility time from now to a moment, for options); `risk/params.rs`: `USD` (the quote of every index), `YEAR_NS`, `canonical_currency`; `risk/params.rs`: `Bounds`, `UnderlyingRiskParams`, `GlobalRiskParams`; `risk/timelock.rs`: `TimelockedAction`, `ActionKey`, `PendingAction`; `risk/history.rs`: `PriceHistory` (`merge`, `append_if_new`, `range`, `remove_range`), `PricePoint`, `HistoryUpload`, `canonical_sha256`; `risk/volatility.rs`: `estimate`, `VolatilityEstimate`; `risk/calendar.rs`: `CalendarEvent`, `day_weight`, `is_weekend`; `risk/state.rs`: `RiskState`, `effective_multiplier`; `risk/index.rs`: `IndexParams` (`validate`, `tightens`), `UnderlyingIndex` (`offer`, `status`, `is_established`), `IndexValue`, `PriceState`; `risk/prices.rs`: `RiskState::price_state`, `is_priced_by_index`, `index_status`, `collateral_priced_by`, `is_deleveraging_only`, `deleveraging_only_series`, `deleveraging_only_asset`, `stale_factor`; `risk/index.rs`: `index_underlying_of` (the index a series' underlying maps to); `risk/xrc.rs`: `index_value_from` (an Exchange Rate Canister answer to an index value), `start_index_timer`. `risk/stress.rs`: `Stresser` (`portfolio`: the stressed loss of holdings in one balance domain, by underlying, revalued from their marks), `PortfolioStress` (`loss`), `UnderlyingStress` (`worst`, `loss`), `StressCase`, `CasePnl`, `StressScenario`, `StressedPeriod`, `StressState`, `RiskState::stress_scenarios`, `stressed_periods`, `stressed_period_points`, `add_stress_scenario`, `add_stressed_period`, `propose_stress_scenario_removal`, `propose_stressed_period_removal`, `MAX_STRESS_SCENARIOS_PER_UNDERLYING`, `MAX_STRESSED_PERIODS_PER_UNDERLYING`.
- `risk/default_fund.rs`: `DefaultFundParams` (`validate`, `raises`), `DefaultFundState`, `split_fee` and `FeeSplit` (how a fee is shared between the default fund, the protocol tranche and the Treasury), `cover_shortfall` and `Cover` (a shortfall through the tranche, the fund, the accounts profitable on the day and the fund's deficit), `WaterfallRecord`, `WaterfallCause`, `LossShare`, `RiskState::default_fund_params`, `protocol_tranche`, `default_fund_target`, `publish_default_fund_target`, `set_default_fund_params`. `risk/waterfall.rs`: `default_fund_account`, `is_default_fund_account` (asked wherever a principal names another's account), `fund_reading` and `FundReading`, `plan_fee_credit` and `FeeCredit::write` (every fee reaches the fund through them), `contribute` and `ContributionError`, `resolve_default` and `Resolution` (an account through the default waterfall; every path that can leave an account negative with no position calls it).
- `risk/liquidation.rs`: `LiquidationParams` (`validate`, `protects`), `LiquidationState`, `maintenance_margin`, `step_quantity`, `liquidation_fee`, `shifted`, `engine_price`, `order_price`, `Uncovered`, `keep_largest`, `requirement`, `requirement_after`, `Opposite`, `adl_allocation`, the limits `REMARGIN_BATCH`, `LIQUIDATIONS_PER_BEAT`, `BEAT_INSTRUCTION_BUDGET`. `risk/heartbeat.rs`: `account_margin` and `Margin` (the margin of an account on the current margin: every reader of IM, MM or the liquidation flag uses it), `ensure_not_in_liquidation`, `remargin_batch`, `liquidation_step`, `run_liquidations`, `start_heartbeat`, `check_open_interest_cap`. `risk/default_fund.rs`: `FUNDED_DOMAINS` (the balance domains that move cash). `risk/xrc.rs`: `run_round` (asks for every index once).
- `trade/service.rs`: `apply_trade_covered` and `LegCover` (a trade whose closed side only reduces, for the clearing's own closures), `preview_closing`. `trade/orders.rs`: `OrderFill` (`plan`, `write_book`: what a fill leaves of a resting order; the market order and the liquidation step both use it).
- `api/settlement/api.rs`: `prepare_settlement_impl`, `apply_settlement_accounting_logic`, `resolve_settlement_defaults`, `settle_series_inner`, `resume_pending_settlements`, `start_settlement_heartbeat`.
- `api/admin/api.rs`: `resume_due_withdrawals`, `start_withdrawal_heartbeat` (run a pass on withdrawal transfers that are unresolved, collateral and Treasury), `list_stalled_withdrawals`.

### Types (`types/`)

- `margin.rs`: `Position`, `PositionKey`, `PositionsMap`, `AccountState` (balance getters and setters per domain, `calculate_equity_usd`, `calculate_raw_equity_i128`, `get_available_margin_usd`).
- `plans.rs`: `FundType`, `PlanStatus` and the durable plans `DepositPlan`, `WithdrawalPlan`, `SettlementPlan`, `FundWithdrawalPlan`, `MigrationPlan`, `ReassignmentPlan` (each with `get_or_create`), `SettlementStatusView`. The deposit plan and the two withdrawal plans implement `TransferPlan` (the `created_at_time`, the memo, `transfer_state`, `store`); `TransferState` tracks their attempts (`is_unresolved`, `begin_attempt`, `attempt_refused`, `count_pass`), and `retry_decision` turns the `TransferRetry` into the automatic retry schedule (`TRANSFER_RETRY_BASE_DELAY_NS`, `TRANSFER_RETRY_MAX_DELAY_NS`; `is_stalled`, `STALLED_AFTER_TRANSFER_ATTEMPTS`).
- `user.rs`: `User`, `DepositId`, `WithdrawalId`, `DepositKey`, `WithdrawalKey`. `payment.rs`: `PaymentIdempotency` (`created_at_time_ns`), `PaymentReceipt`, `transfer_memo` (the memo of a plan's transfer, from its key), `TransferTrace`, `PendingReason`, `LedgerHistory`.
- `event.rs`: `Event`, `EventType` (`realises_cash`: the kinds whose `qty` is realised cash, `Settled` and `Redeemed`; `carries_cash`: those and `LossShared`, what the profit of a day is summed from; `shows_in_account_history`: the kinds an account reads in `get_trade_history`), `SeriesTradePoint` (`notional_usd_base`), `SeriesVolumeAggregate` (`record`).
- `leaderboard.rs`: `LeaderboardWindow` (`period_id`, `prior_period_id`), `PnlAggregate`. `price_history.rs`: `PriceHistoryInterval` (`bucket_ns`, `bucket_start`).
- `novation.rs`: `TransferLeg`, `PositionTransferOffer`, `TransferAnswer`, `TransferRejection`, `PositionInTransfer`, `OutgoingTransfer`, `OutgoingTransferStatus`, `IncomingTransfer`, `LegChange`, `PositionTransferError`, and the limits `MAX_TRANSFER_LEGS`, `TRANSFER_ACCEPT_WINDOW_NS`, `TRANSFER_RETRY_INTERVAL`.
- `errors.rs`: `CommonError`, `AmountOverflow` (an amount or a quantity that does not fit; every error enum of a money path converts from it). `state.rs`: `Config`, `StableState`, `PositionProof` (the proofs the earlier transfer flow left in state; nothing issues one). `stats.rs`, `http.rs`, `trade.rs`, `account.rs`.

### State (`memory.rs`)

- Every state map (`CONFIG`, `POSITIONS`, `ACCOUNT_STATES`, `SERIES`, `EVENTS`, the plan maps, `TREASURY`, `RISK_STATE`, the indexes) and `save_state`, `restore_state`.
- `cached_transfer_fee`, `update_cached_transfer_fee`: the ledger fee cache with `BadFee` retry.
- `note_ledger_block`, `ledger_tip` (`LEDGER_TIPS`): per ledger, the index after the highest block it returned as a receipt, where the search for a later transfer starts. `note_ledger_history`, `ledger_history` (`LEDGER_HISTORIES`): per ledger, how its history is read.
- `index_executed_trade`, `index_settled_events` and the `rebuild_*` functions for the derived indexes.

### Guards (`guards.rs`)

- Re-exports the two shared guards.
- `caller_is_risk_admin`, `caller_is_risk_admin_or_controller`.
- `caller_is_equity_reader`: a controller, or a principal on `EQUITY_READERS` (set by `set_equity_readers`); guards `aggregate_total_equity`, the one query that returns another principal's own figure.

## Registry (`src/registry/src/`)

- `guards.rs`: the two shared guards (re-exported), `has_engine_role`, `has_engine_role_on`, `is_engine_creator`, `is_engine_oracle_admin`.
- `api/groups.rs`: `is_trading_authorized` (the query the clearing calls before a trade); `api/oracles.rs`: `is_oracle_authorized`; `api/access.rs`: `set_social_limits`, `get_social_limits`; `api/clearings.rs`: `add_clearing`, `remove_clearing`, `is_clearing` (the query a clearing calls before it offers positions to, or takes them from, another canister), `list_clearings`.
- `utils.rs`: `canonical_id_part` (normalise an identifier part).
- `memory.rs`: `SERIES_STORE`, `ORACLE_STORE`, `GROUPS_STORE`, `ENGINE_STORE`, `CLEARING_STORE`, `SOCIAL_CREATION_LOG`, `SOCIAL_LIMITS`, the id counters, `save_state`, `restore_state`.

## Minter (`src/minter/src/`)

- `state/mod.rs`: `read_config`, `set_config`, `apply_upgrade`, `claim_mint_request` (a mint request by its key, within the retention; drops older records), `record_mint_block`, `MintInFlight`. `utils.rs`: `to_account`. `guards.rs`: `caller_is_authorized`, and the two shared guards (re-exported).

## Test fixtures

- Unit (clearing trade): `src/clearing/src/api/trade/tests/utils.rs`: `setup_test_state`, `execute_trade_checked`, `settle_series_checked`, `verify_cash_balance`, `verify_reserved_margin`, `verify_position_qty`, `create_test_user`. Unit (clearing risk): the `tests` module of `src/clearing/src/risk/marks.rs` shares its fixtures with the crate's other tests: `state` (BTC with an index, both rates), `with_history` (a floored volatility), `series`, `percent`, `admin`, `not_controller`, `NOW`. Unit (default fund): the `tests` module of `src/clearing/src/risk/waterfall.rs` shares `reset`, `list_icp`, `set_account`, `cash`, `icp`, `set_tranche`, `tranche` and `ONE_ICP`. `apply_trade_ungated` in `src/clearing/src/trade/service.rs` (test builds only) applies a trade with no gate in front, to prove the accounting of trades a gate refuses today.
- Integration (`src/clearing/tests/it/utils/`): `TestSetup` (`default`, `with_icp`, `with_all_ledgers`; `second_clearing`, which deploys another clearing canister next to the fixture's and returns a view of the fixture that acts on it; `stop_ledger`, `start_ledger`; `remember_clearing`, `forget_since`: put the clearing back to what it knew before an answer reached it; `upgrade_clearing`, `rewrite_clearing_state`: an ordinary upgrade, and one that restores a saved state the test edited), `deploy_ledger_minted_by` and `test_user` in `test_environment.rs`; `Risk` (`update`, `execute`, `pass_timelock`, `make_admin`, `backfill_days`) in `risk.rs` and `Prices` (`new`, `configure`, `round`, `answer`), `trade`, `accepted` in `prices.rs`: a risk administrator, an index fed by the Exchange Rate Canister mock and a matched trade, for any test of the risk engine; `PicCanister`, `PicCanisterBuilder`, `PicCanisterTrait` (`update`, `query`) in `pic_canister.rs`; `TradeHelperTrait` (`setup_vusd`, `setup_icp`, `setup_ckusdc`, `deposit_collateral`, `add_binary_series`, `add_categorical_series`, `add_linear_series`, `add_option_series`, `add_scheduled_binary_series`, `add_expired_binary_series`, `setup_icrc_asset`, `setup_evm_asset`, `submit_limit_order`, `register_engine`, `grant_engine_role`, `fork_binary_series`) and `SetupIcrcAsset` in `trade_helper.rs`; `assert_ok_value`, `assert_unauthorized`, `assert_err_msg`, `assert_decimal_eq` in `assertions.rs`; `settlement_equity`, `settlement_balance`, `ledger_balance` in `balances.rs`; ledger and principal constants in `constants.rs` and `mock.rs`; a mock ICRC ledger in `mock_ledger.rs`.

## Scripts (`scripts/`)

- `utils.sh`: `check_network` (accept `local`, `staging` or `ic`, with or without leading dashes).
- `init.common.sh`: shared init configuration (token IDs, decimals, prices).
- `init.market.common.sh`: `resolve_maker_identity`, `place_outcome_orders`, `fetch_and_parse_markets`, `deposit_all_collateral`, `compute_required_base_units`, `read_ledger_balance`, `place_scalar_orders_random`, `place_categorical_orders_random` and their helpers. Market seeders (`init.market.*.sh`) build on these.
- `list.did.sh [REVISION]`: prints each canister built here with its `.did` file (the `src/` entries of `dfx.json`, at a git revision if given), one `<canister><TAB><path>` per line. Every script that walks the Candid interfaces (`lint.did.sh`, `check.did.compat.sh`, `check.did.live.sh`) reads them from it.
- `check.did.live.sh <NETWORK>`: before a deploy, compares each `.did` with the interface installed on the network and exits 0 (compatible), 2 (a break: deploy it only with the force tick) or 1 (the check failed). `deploy.yml` runs it.
- `build.index.args.sh`: the index init or upgrade argument; `RETRIEVE_BLOCKS_INTERVAL_SECONDS` is how often the index polls the ledger, on every network.
- `build.*.sh`, `download.*.sh`, `did.sh`, `check.did.compat.sh`, `format.*.sh`, `lint.*.sh`, `reinstall.sh`, `record.module-hashes.sh`, `send.tokens.sh`: one job each, called from `package.json` and CI.
