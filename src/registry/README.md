# Series Registry Canister

The Series Registry is a neutral, public directory for derivative contract series. It provides a centralised location for discovering instruments and their canonical parameters.

## Core Responsibilities

- **Registration**: Allows for the creation of new derivative series with deterministic IDs.
- **Discovery**: Provides query methods to search and list series with advanced cursor-based pagination.
- **Metadata Management**: Stores underlying asset, expiry, payoff type, strike, payout unit, and oracle information.

## API Overview

### Updates

- `add_series(params)` / `fork_series(params)`: Registers a new series, or a restricted copy of an existing one. Returns the canonical `SeriesId`. Controllers and Engine `Creator`s may register any series; any other user only social markets, within the social rate limits.
- `update_series_metadata(params)`: Edits what a series says about itself, never its terms.
- `add_oracle(params)`: Registers a new oracle source.
- `update_oracle_metadata(params)`: Updates metadata for an existing oracle.
- `add_clearing(principal)` / `remove_clearing(principal)`: Controller only. Keeps the list of clearing canisters.
- `register_engine(params)`, `grant_engine_role(params)` and the other engine methods: who may create series and manage oracles ([engines](../../docs/architecture/engines.md)).
- `create_group(params)`, `add_group_members(params)`, `update_trading_access(params)` and the other group methods: who may trade a restricted series ([closed circles](../../docs/architecture/closed-circles.md)).

### Queries

- `get_series(series_id)`: Retrieves a specific series by its ID.
- `list_series(pagination)`: Returns a paginated list of all series.
- `list_series_with(params)`: Returns a paginated list of series filtered by custom criteria.
- `get_oracle(oracle_id)`: Retrieves oracle metadata.
- `is_clearing(principal)` / `list_clearings()`: Whether a canister is a listed clearing, and the list. A clearing moves positions only to, and takes them only from, a listed one.

## Current Limitations & Roadmap

- **[PLANNED] Governance Integration**: Transition ownership and authorized creator management to a DAO/governance model.
