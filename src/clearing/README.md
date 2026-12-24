# Clearing Engine Canister

The Clearing Engine acts as a Central Counterparty (CCP) for derivative trades. it manages risk, margin, and settlement for all registered series.

## Core Responsibilities

- **Margin Management**: Tracks user collateral balances and calculates maintenance margin requirements.
- **Trade Clearing**: Validates matched trades from exchanges and updates buyer/seller positions.
- **Settlement**: Executes a multi-phase, idempotent settlement process for expiring series.
- **Domain Management**: Supports multiple balance domains (core: `Settlement`, `Playground`; optional branded domains such as `ViciXp`) with identical risk enforcement and configurable policies. Users can migrate their full state between domains. See **[Balance domains](../../docs/architecture/balance-domains.md)** for defaults vs app-specific domains.
- **Position Novation**: Moves positions to another clearing canister the registry lists ([plan](../../docs/plans/position-novation-implementation.md)):
  1. **Start**: A controller asks the source clearing to move legs of one series that net to zero, at one valuation price.
  2. **Prepare**: The source checks the legs and holds their positions, unchanged.
  3. **Offer**: The source calls the destination, which knows the calling canister from the call itself.
  4. **Answer**: The destination checks that every account's equity covers the margin it would hold, puts the legs in its book, and keeps its answer.
  5. **Commit**: On `Accepted` the source realises each leg at the valuation price and releases its margin.
  6. **Abort**: On a refusal, or when the offer is withdrawn through the destination, the source frees the legs as they were.

## Architecture: The Idempotency Pattern

The canister follows a strict **Plan-Execute-Finalise** pattern for all sensitive operations (deposits, withdrawals, and settlements):

1. **Phase A (Plan)**: Deterministic validation, no `await` calls, the plan stored in the canister's state, which an upgrade carries over.
2. **Phase B (Execute)**: Asynchronous ledger interactions using idempotency keys (`created_at_time`).
3. **Phase C (Finalise)**: Atomic update of internal accounts once ledger confirmations are received.

## API Overview

- `submit_matched_trade(params)`: Submits a trade for clearing.
- `get_orders()` / `get_trade_history()`: Queries active orders and past trades.
- `deposit_collateral(params)` / `withdraw_collateral(params)`: Manages user funds.
- `settle_series(params)`: Initiates settlement for an expired series.
- `start_position_transfer(params)`: Moves positions that net to zero to another clearing (`resume_position_transfer`, `abort_position_transfer`, `get_position_transfer`, `list_pending_position_transfers` follow one through).
- `accept_position_transfer(offer)` / `cancel_position_transfer(transfer_id)`: Called by another clearing, to offer positions or withdraw the offer.
- `migrate_domain(params)`: Atomically migrates a user's balances, cash, margin, and orders from one domain to another (idempotent).
- `get_domain_policies()` / `update_domain_policy(params)`: Admin endpoints to read/update per-domain policy (deposits, withdrawals, fee overrides).

## Current Limitations & Roadmap

- **[MISSING] Authorized Exchanges**: `submit_matched_trade` is open to controllers only; a venue that is not one cannot be authorized yet.
- **[PLANNED] Multi-Asset Margin**: Upgrading `required_margin` to be per-asset instead of a total value.
- **[PLANNED] Automation**: Timers for auto-syncing series and refreshing user balances.
