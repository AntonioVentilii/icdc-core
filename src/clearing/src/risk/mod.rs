//! Risk engine of `docs/risk/margin-model.md`. Phase 1: roles, bounds, timelock, price history and
//! volatility. Phase 2: the price index of each underlying, which prices the collateral mapped to
//! it. Phase 3: marks, with the option maths behind them (the normal distribution, Black-76 and
//! the implied-volatility solver). Phase 4: the stress library, the scenarios and stressed
//! periods of each underlying and the loss of a portfolio under them. Phase 5: the default fund
//! and the default waterfall, which settlement runs through, and re-margining, liquidation and
//! the open interest cap on a heartbeat.
//!
//! Margin is still the current one ([`margin_engine_active`]); see
//! `docs/plans/margin-phase-1-implementation.md`, `docs/plans/margin-phase-2-implementation.md`,
//! `docs/plans/margin-phase-3-implementation.md`, `docs/plans/margin-stress-implementation.md`
//! and `docs/plans/margin-liquidation-implementation.md`.

pub mod black76;
pub mod calendar;
pub mod default_fund;
pub mod fixed;
pub mod heartbeat;
pub mod history;
pub mod index;
pub mod liquidation;
pub mod marks;
pub mod normal;
pub mod params;
pub mod prices;
pub mod state;
pub mod stress;
pub mod timelock;
pub mod volatility;
pub mod waterfall;
pub mod xrc;

/// Whether liquidation and risk-based initial margin are running (`docs/risk/margin-model.md`,
/// phases 5 and 6).
///
/// This is the one place that says so. Everything that needs the margin engine asks here and
/// refuses with its own error while the answer is no. Phase 5 builds the default fund and
/// liquidation on the current margin, under which a short option reserves nothing, so the answer
/// stays no until phase 6 brings the initial margin that sizes one, and switches it on here.
#[must_use]
pub const fn margin_engine_active() -> bool {
    false
}
