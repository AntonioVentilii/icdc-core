# Testing

Where tests live in `icdc-core`, how they are written and how to run them. Every new feature and every bug fix comes with tests, and existing tests pass before and after the change. The invariants they protect are in [`domain.md`](domain.md#6-invariants).   

## Two layers

| Layer       | Where                                                                                                                                                                                                                                                | Runs with                                           |
| ----------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------- |
| Unit        | a `#[cfg(test)] mod tests` at the bottom of the file under test, moved to `<file>/tests.rs` when the tests outgrow the code (`src/registry/src/api/series/tests.rs`); the trade domain splits its scenarios into `src/clearing/src/api/trade/tests/` | `npm run test:unit` (`cargo test --lib --bins`)     |
| Integration | `src/clearing/tests/it/<area>.rs`, one module per area, registered in `src/clearing/tests/it/main.rs`; the canisters run on PocketIC                                                                                                                 | `npm run test:integration` (`cargo test --test it`) |

There is no dfx-based test suite: integration tests deploy the real wasms (clearing, registry, minter, ledgers) into PocketIC.

## Unit tests

- Test the pure core (`*_impl`, `*_logic`, payoff and margin functions) with state built in the test. Reset the `thread_local` maps you touch and clean up after the test, as `assert_series_not_settled_rejects_series_with_plan` does in `src/clearing/src/utils/series.rs:192`.
- Use the trade helpers in `src/clearing/src/api/trade/tests/utils.rs` (`setup_test_state`, `execute_trade_checked`, `settle_series_checked`, `verify_cash_balance`, `verify_reserved_margin`, `verify_position_qty`, `create_test_user`) instead of building accounts by hand.
- Mandatory coverage for any change to validation or accounting:
  - every validation failure path (for example `InsufficientMargin`);
  - the state after a mutation (equity, cash balance, reserved margin, positions);
  - decimal scaling, especially with assets of mixed decimals;
  - the limits of the integer range (`i128::MAX`, `u128::MAX`, `MAX_ORDER_QTY`): the largest figure that fits is exact, the next one is refused with the typed error and changes nothing (`src/clearing/src/api/trade/tests/checked_amounts.rs`, `src/clearing/src/utils/amounts.rs`);
  - the edge cases of margin, settlement and transfers. Use property-style loops over inputs where they fit, as `settlement_exhaustive.rs` does.
- `now_ns()` returns `0` off-chain, so pass explicit `now` values to time-dependent cores.
- `canister_id()` returns the anonymous principal off-chain, so in a unit test the default fund's account (`default_fund_account`) is the account of the anonymous principal, which `create_test_user(4)` also is (its one byte is the anonymous principal's). Do not use user 4 as a party to a trade or a transfer.

## Integration tests

- Start from a fixture in `src/clearing/tests/it/utils/test_environment.rs`: `TestSetup::default()` (no collateral ledgers), `TestSetup::with_icp()`, `TestSetup::with_all_ledgers()`. Users come from `test_user(id)`.
- Each fixture is deployed once per test process and saved under `target/pocket-ic-fixtures/`; every test then starts its own PocketIC instance from a copy of that state, so tests stay isolated and a fixture costs a fraction of a second instead of seconds. A change to what a fixture deploys goes in `TestSetup::deploy`.
- Every canister of a fixture lives on one application subnet, under the ID PocketIC assigns. Read a ledger's ID from the fixture (`env.ledgers["ICP"].canister_id()`), never from a mainnet ID: PocketIC adds the subnet that owns a mainnet ID (NNS, fiduciary, another application subnet), and each extra subnet slows every round of every test.
- A flow between two clearings deploys the second one with `TestSetup::second_clearing()` and lists both in the registry (`add_clearing`), as `Clearings::new` in `novation.rs` does. A call whose outcome the caller does not learn is produced by stopping the canister it calls (`pic.stop_canister`); the timer that asks again is reached with `advance_time` and bounded ticks (`Clearings::wait_for_answer`).
- Two messages submitted in the same round run in an order the subnet picks. Assert what must hold whichever goes first, not the order. Likewise, how many ticks a timer or a chain of calls takes is PocketIC's choice and differs between a fresh instance and one started from a saved fixture: tick until the effect shows, with a bound, as `Prices::round` in `prices.rs` does.
- Call canisters through `PicCanisterTrait` (`update`, `query`, `src/clearing/tests/it/utils/pic_canister.rs:54`) and set up markets and collateral through `TradeHelperTrait` (`src/clearing/tests/it/utils/trade_helper.rs:55`).
- Assert with `src/clearing/tests/it/utils/assertions.rs` (`assert_ok_value`, `assert_unauthorized`, `assert_err_msg`, `assert_decimal_eq`) and read balances with `utils/balances.rs` (`settlement_equity`, `settlement_balance`, `ledger_balance`); take principals, asset IDs and ledger fees (`ICP_FEE`) from `utils/constants.rs` and `utils/mock.rs`.
- To test a ledger call whose outcome the clearing does not know, use the fixture, not a mock ledger: `TestSetup::stop_ledger` makes a call fail in transit with nothing executed; `remember_clearing` before a call and `forget_since` after it leave the transfer on the ledger and the clearing as it was before the answer, which is a lost answer (`lost_answer_is_found_in_the_ledger_history` in `collateral.rs`). Advance the clock by more than a day to put a transfer outside the ledger's deduplication window. A test that needs a ledger of its own (the ICP ledger wasm, or a ledger that archives after a few blocks) deploys it next to the fixture and registers it as an asset, as `Fixture::new` in `ledger_history.rs` does.
- Cover the end-to-end flow a change touches: deposit, trade, settlement, withdrawal. Check final balances against expected values, and that a failed step changed nothing (`atomicity.rs`).
- Significant changes to an API or to state logic need an integration test, not only unit tests. So do cross-canister changes.
- A state no call of the canister can produce (one written by an earlier release, or a position a gate does not let through yet) is written where an upgrade reads it, never through an endpoint added for the test: upgrade so the canister saves its state, decode `StableState` from stable memory, change it, write it back, and upgrade again without running `pre_upgrade` (`TestSetup::rewrite_clearing_state` in `src/clearing/tests/it/utils/test_environment.rs`, which the option and default-fund tests use). Two installs in a row hit the subnet's rate limit: the fixture retries a round at a time, with a bound; an ordinary upgrade is `TestSetup::upgrade_clearing`.

## Naming

Name a test after the behaviour it proves, in `snake_case` and without a `test_` prefix (clippy's `redundant_test_prefix` is denied): `scheduled_series_opens_inclusively_at_start`, `get_settlement_status_nonexistent`.

## Running

```bash
npm run test:unit                              # all unit tests, -D warnings
scripts/pic-install                            # once per machine
npm run build                                  # the integration tests load the built wasms
npm run test:integration                       # all integration tests
scripts/test.integration.sh --shard 2/4        # the second of four slices, as one CI job runs it
cargo test --test it -p clearing settlement    # one area or one test by name
```

A failing test is a signal: fix the code, or fix the test in its own change with the reason. Never commit `#[ignore]` to get to green.
