//! Risk engine of `docs/risk/margin-model.md`. Phase 1: roles, bounds, timelock, price history and
//! volatility. Phase 2: the price index of each underlying, which prices the collateral mapped to
//! it. Phase 3: marks, with the option maths behind them (the normal distribution, Black-76 and
//! the implied-volatility solver). Phase 4: the stress library, the scenarios and stressed
//! periods of each underlying and the loss of a portfolio under them.
//!
//! Nothing in this module feeds margin yet ([`margin_engine_active`]); see
//! `docs/plans/margin-phase-1-implementation.md`, `docs/plans/margin-phase-2-implementation.md`,
//! `docs/plans/margin-phase-3-implementation.md` and `docs/plans/margin-stress-implementation.md`.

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
pub mod stress;
pub mod timelock;
pub mod volatility;
pub mod xrc;

/// Whether liquidation and risk-based initial margin are running (`docs/risk/margin-model.md`,
/// phases 5 and 6).
///
/// This is the one place that says so. Everything that needs the margin engine asks here and
/// refuses with its own error while the answer is no, so the phases that build the engine switch
/// it on in one place.
#[must_use]
pub const fn margin_engine_active() -> bool {
    false
}
