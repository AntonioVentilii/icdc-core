# vUSD in the clearing

How the clearing uses `vUSD`, its internal accounting unit, and where each property is kept. The rules are in [`domain.md`](domain.md#4-the-internal-usd-ledger-vusd).

## Cash is a figure in the account, not a deposit

`vUSD` is the unit of the cash balance of an account (`cash_balances_usd` in [`margin.rs`](../../src/clearing/src/types/margin.rs), one per balance domain): the profit and loss its trades and settlements realised. Nobody deposits or withdraws it: `deposit_collateral` and `withdraw_collateral` refuse the internal asset ([`collateral/api.rs`](../../src/clearing/src/api/collateral/api.rs), test `vusd_cannot_be_deposited`), and it cannot be registered as collateral (test `vusd_registration_checks`).

## Equity counts cash at face value

`calculate_raw_equity_i128` ([`margin.rs`](../../src/clearing/src/types/margin.rs)) adds the cash balance to the collateral of the domain. Collateral is valued at its price after its haircut; cash has neither.

## Margin is reserved, not deducted

Opening a position or resting an order raises `reserved_margins_usd` and leaves cash and equity as they are; what is free is equity minus the reservation. The tests of [`vusd.rs`](../../src/clearing/tests/it/vusd.rs) check cash, equity and available margin after a trade.

## The clearing controls the ledger

The clearing canister is a controller of the `vUSD` ledger; [`scripts/init.clearing.sh`](../../scripts/init.clearing.sh) adds it when it is not one yet.
