//! Risk engine of `docs/risk/margin-model.md`. Phase 1: roles, bounds, timelock, price history and
//! volatility. Phase 2: the price index of each underlying, which prices the collateral mapped to
//! it.
//!
//! Nothing in this module feeds margin yet; see `docs/plans/margin-phase-1-implementation.md` and
//! `docs/plans/margin-phase-2-implementation.md`.

pub mod calendar;
pub mod fixed;
pub mod history;
pub mod index;
pub mod params;
pub mod prices;
pub mod state;
pub mod timelock;
pub mod volatility;
pub mod xrc;
