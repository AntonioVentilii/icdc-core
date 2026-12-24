# Balance domains

The clearing canister partitions collateral, margin, and per-series trading into **`BalanceDomain`** values (`shared::types::domain`). Domains are protocol-level labels; the engine does not know about specific apps or brands.

## Core domains

| Domain           | Role                                                         |
| ---------------- | ------------------------------------------------------------ |
| **`Settlement`** | Production collateral (e.g. mainnet ICP, ckUSDC).            |
| **`Playground`** | Testnet / sandbox collateral (e.g. TESTICP, Sepolia assets). |

The placeholder `internal_ledger` entry of the clearing config allows **only** these two. A collateral asset inherits nothing: whoever registers it names its `allowed_balance_domains`.

## App-specific / branded domains

Additional variants (e.g. **`ViciXp`** for VICI loyalty points) exist so **points-only** margin can stay separate from **`Playground`** test assets, without a second clearing canister.

Properties:

- They are **opt-in**: no asset allows them by default. Operators attach them when registering or updating a collateral asset (`register_icrc_asset`, `update_collateral_allowed_domains`).
- **Series** in the registry declare a `balance_domain`; markets for XP use the branded domain, testnet markets use `Playground`, production uses `Settlement`.
- Adding a **new** named domain is a **code change**: extend `BalanceDomain` in `src/shared`, bump Candid (`.did` files), deploy; then wire assets and series to that domain.

**`Social`** is the domain of the social markets: bets on something that is not money, with no collateral and no margin behind them.

Consumer apps stay out of the protocol: the clearing only sees domains and asset allowlists.

## Related code

- `src/shared/src/types/domain.rs`: `BalanceDomain`, `AllowedBalanceDomains`, `DomainPolicy`
- `src/clearing/src/api/admin/api.rs`: `register_icrc_asset`, `update_collateral_allowed_domains`, `update_domain_policy`
- `scripts/init.common.sh`: domain Candid snippets (`CLEARING_DOMAINS_*`) and default ledger IDs / prices for init
- `scripts/init.clearing.sh`: `update_domain_policy` for `Settlement`, `Playground` and `ViciXp`, and `register_icrc_asset` (e.g. ICP → Settlement, VXP → `ViciXp`)
