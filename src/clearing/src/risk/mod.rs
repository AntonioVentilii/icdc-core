//! Risk engine of `docs/risk/margin-model.md`. Phase 1: roles, bounds, timelock, price history and
//! volatility. Phase 2: the price index of each underlying, which prices the collateral mapped to
//! it. Phase 3: marks, with the option maths behind them (the normal distribution, Black-76 and
//! the implied-volatility solver).
//!
//! Nothing in this module feeds margin yet; see `docs/plans/margin-phase-1-implementation.md`,
//! `docs/plans/margin-phase-2-implementation.md` and
//! `docs/plans/margin-phase-3-implementation.md`.

pub mod black76;
pub mod calendar;
pub mod fixed;
pub mod history;
pub mod index;
pub mod marks;
pub mod normal;
pub mod params;
pub mod prices;
pub mod state;
pub mod timelock;
pub mod volatility;
pub mod xrc;
