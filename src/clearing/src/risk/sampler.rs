//! Daily sampling of index prices into the price history (`docs/risk/margin-model.md`, section
//! 9.2).
//!
//! **Disabled in phase 1.** The only live price available today is the collateral oracle written
//! by a single authorized principal (`update_asset_price`), which the design retires because one
//! bad print would sit in the history for years and distort the volatility floor. Until phase 2
//! the history only grows through hash-checked, timelocked backfill uploads.
//!
//! Turning [`SAMPLER_ENABLED`] on is the last step of enabling the sampler, not the only one. What
//! is wired here is a placeholder, and phase 2 replaces two parts of it first:
//!
//! - **The price source.** [`sample_now`] still reads the collateral oracle. It has to read the
//!   robust multi-source index instead.
//! - **The schedule.** The hourly timer first fires an hour after `init` or `post_upgrade`, so the
//!   time of day of a sample moves with every upgrade. The design samples every underlying at one
//!   fixed daily UTC cut, which keeps the returns 24 hours apart.
//!
//! A compile-time assertion below keeps the switch off until both are done.

use core::time::Duration;

use ic_cdk::api::canister_self;
use ic_cdk_timers::set_timer_interval;

use crate::{
    memory::{ASSET_METRICS, RISK_STATE},
    utils::system::now_ns,
};

/// Whether the daily sampler runs. Off until phase 2 has replaced the price source and the
/// schedule (see the module documentation).
pub const SAMPLER_ENABLED: bool = false;

// The change that replaces the price source and the schedule removes this assertion; until then
// turning the switch on does not build.
const _: () = assert!(
    !SAMPLER_ENABLED,
    "replace the sampler's price source and schedule before enabling it"
);

/// The sampler runs hourly and appends at most one point per underlying per UTC day, so a missed
/// hour never loses a day. A placeholder for the fixed daily cut of phase 2.
const SAMPLER_INTERVAL: Duration = Duration::from_hours(1);

/// Arms the hourly sampler when [`SAMPLER_ENABLED`] is on. Called from both `init` and
/// `post_upgrade`, since interval timers do not survive an upgrade.
pub(crate) fn start_risk_sampler() {
    if !SAMPLER_ENABLED {
        return;
    }
    set_timer_interval(SAMPLER_INTERVAL, || async {
        sample_now();
    });
}

/// Appends today's point for every underlying with a fresh price. Returns the number of points
/// appended. No principal calls the sampler, so the audit log attributes each point to the canister
/// itself.
pub(crate) fn sample_now() -> usize {
    let now = now_ns();
    let metrics = ASSET_METRICS.with(|m| m.borrow().clone());
    RISK_STATE.with(|state| {
        state
            .borrow_mut()
            .sample_daily(canister_self(), now, &|asset_id| {
                metrics
                    .get(asset_id)
                    .map(|m| (m.price_usd.clone(), m.last_updated_ns))
            })
    })
}
