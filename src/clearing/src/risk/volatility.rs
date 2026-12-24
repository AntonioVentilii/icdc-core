//! Volatility: EWMA with a floor, volatility time and multiplier composition
//! (`docs/risk/margin-model.md`, sections 3 and 6). All figures are daily, per unit of volatility
//! time.

use std::collections::BTreeMap;

use crate::risk::{
    calendar::{day_of, day_weight, CalendarEvent, NS_PER_DAY},
    fixed::{Fixed, FixedError},
    history::PricePoint,
};

/// Number of normalized returns averaged to seed the EWMA recursion.
pub const EWMA_SEED_RETURNS: usize = 20;

/// Minimum number of normalized returns needed for an estimate.
pub const MIN_RETURNS: usize = EWMA_SEED_RETURNS + 1;

/// Minimum number of normalized daily returns before the long-run volatility and the floor are
/// published (`hs_min_observations` of the design, section 13). Below it the estimate is
/// provisional: a "long run" over a few weeks of data would mislead anyone backtesting against it.
pub const LONG_RUN_MIN_RETURNS: usize = 250;

/// The longest interval [`volatility_time_until`] measures: ten years.
pub const MAX_VOLATILITY_TIME_DAYS: u32 = 3_660;

/// A volatility estimate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VolatilityEstimate {
    /// Square root of the EWMA variance.
    pub sigma_ewma: Fixed,
    /// Square root of the mean normalized squared return over the whole history. `None` while the
    /// estimate is provisional.
    pub sigma_long_run: Option<Fixed>,
    /// `max(sigma_ewma, floor_ratio x sigma_long_run)`. `None` while the estimate is provisional.
    pub sigma_used: Option<Fixed>,
    /// Number of normalized returns used.
    pub returns: usize,
    /// Fewer than [`LONG_RUN_MIN_RETURNS`] returns: only the EWMA is published.
    pub is_provisional: bool,
}

/// Squared log returns between consecutive points, each divided by the volatility time elapsed
/// between them.
///
/// Elapsed volatility time counts the days after the earlier point up to and including the later
/// one, with weekends weighted by `weekend_weight`. Event weights are not applied to history, so
/// event variance stays in the data the model learns from. A pair whose elapsed volatility time is
/// zero is skipped.
pub fn normalized_squared_returns(
    points: &[PricePoint],
    weekend_weight: Fixed,
) -> Result<Vec<Fixed>, FixedError> {
    let mut returns = Vec::with_capacity(points.len().saturating_sub(1));
    for pair in points.windows(2) {
        let (earlier, later) = (pair[0], pair[1]);
        let mut elapsed = Fixed::ZERO;
        for day in earlier.date.saturating_add(1)..=later.date {
            elapsed = elapsed.checked_add(day_weight(day, weekend_weight))?;
        }
        if elapsed == Fixed::ZERO {
            continue;
        }
        let log_return = later.price.checked_div(earlier.price)?.ln()?;
        let squared = log_return.checked_mul(log_return)?;
        returns.push(squared.checked_div(elapsed)?);
    }
    Ok(returns)
}

/// EWMA and long-run volatility with the floor of section 6.2. `None` when fewer than
/// [`MIN_RETURNS`] returns exist.
///
/// The recursion is seeded with the mean of the first [`EWMA_SEED_RETURNS`] returns, then
/// `variance = lambda x variance + (1 - lambda) x x_t` for each following return.
pub fn estimate(
    returns: &[Fixed],
    lambda: Fixed,
    floor_ratio: Fixed,
) -> Result<Option<VolatilityEstimate>, FixedError> {
    if returns.len() < MIN_RETURNS {
        return Ok(None);
    }

    let (seed, rest) = returns.split_at(EWMA_SEED_RETURNS);
    let mut variance = mean(seed)?;
    let decay_complement = Fixed::ONE.checked_sub(lambda)?;
    for x in rest {
        variance = lambda
            .checked_mul(variance)?
            .checked_add(decay_complement.checked_mul(*x)?)?;
    }

    let sigma_ewma = variance.sqrt()?;
    if returns.len() < LONG_RUN_MIN_RETURNS {
        return Ok(Some(VolatilityEstimate {
            sigma_ewma,
            sigma_long_run: None,
            sigma_used: None,
            returns: returns.len(),
            is_provisional: true,
        }));
    }
    let sigma_long_run = mean(returns)?.sqrt()?;
    let floor = floor_ratio.checked_mul(sigma_long_run)?;
    Ok(Some(VolatilityEstimate {
        sigma_ewma,
        sigma_long_run: Some(sigma_long_run),
        sigma_used: Some(sigma_ewma.max(floor)),
        returns: returns.len(),
        is_provisional: false,
    }))
}

/// Volatility time over the next `horizon_days` UTC days, starting with today (section 6.3).
///
/// The horizon is the days `today ..= today + horizon_days - 1`. Each day contributes its day
/// weight. Each calendar event at or after `now` and on one of those days adds
/// `(weight - 1) x day_weight x ramp` to its own day, with
/// `ramp = 1 - (event_time - now) / (horizon_days x 1 day)`: an event far in the horizon
/// contributes almost nothing and reaches its full weight as it arrives, so margin never jumps when
/// an event enters the horizon. An event of weight below 1 (a market holiday) lowers its day.
///
/// Each day's total is clamped at zero before summing, so overlapping holidays can at most remove
/// their own day, never another one.
pub fn volatility_time(
    now_ns: u64,
    horizon_days: u32,
    weekend_weight: Fixed,
    events: &[CalendarEvent],
) -> Result<Fixed, FixedError> {
    let today = day_of(now_ns);
    let horizon_ns = u64::from(horizon_days).saturating_mul(NS_PER_DAY);
    let mut total = Fixed::ZERO;
    for offset in 0..horizon_days {
        let day = today.saturating_add(offset);
        let base = day_weight(day, weekend_weight);
        let mut day_total = base;
        for event in events {
            if event.time_ns < now_ns || day_of(event.time_ns) != day {
                continue;
            }
            let remaining =
                Fixed::from_ratio(i128::from(event.time_ns - now_ns), i128::from(horizon_ns))?;
            let ramp = Fixed::ONE.checked_sub(remaining)?.max(Fixed::ZERO);
            let extra = event
                .weight
                .checked_sub(Fixed::ONE)?
                .checked_mul(base)?
                .checked_mul(ramp)?;
            day_total = day_total.checked_add(extra)?;
        }
        total = total.checked_add(day_total.max(Fixed::ZERO))?;
    }
    Ok(total)
}

/// Volatility time from `now_ns` to `until_ns`, in days: what the option marks measure time to
/// expiry in (phase 3 plan, decision 6).
///
/// Each UTC day contributes its day weight times the share of the day inside the interval. Each
/// calendar event at or after `now_ns` and before `until_ns` adds `(weight - 1) x day_weight` to
/// its own day, in full: the ramp of [`volatility_time`] spares margin a jump when an event
/// enters the MPOR, and an option's value has no such horizon. Each day's total is clamped at
/// zero, as there.
///
/// Fails with [`FixedError::Overflow`] beyond [`MAX_VOLATILITY_TIME_DAYS`], so the loop over days
/// is bounded whatever the expiry.
pub fn volatility_time_until(
    now_ns: u64,
    until_ns: u64,
    weekend_weight: Fixed,
    events: &[CalendarEvent],
) -> Result<Fixed, FixedError> {
    if until_ns <= now_ns {
        return Ok(Fixed::ZERO);
    }
    let first_day = day_of(now_ns);
    let last_day = day_of(until_ns - 1);
    if last_day - first_day >= MAX_VOLATILITY_TIME_DAYS {
        return Err(FixedError::Overflow);
    }

    let mut extra_by_day: BTreeMap<u32, Fixed> = BTreeMap::new();
    for event in events {
        if event.time_ns < now_ns || event.time_ns >= until_ns {
            continue;
        }
        let day = day_of(event.time_ns);
        let extra = event
            .weight
            .checked_sub(Fixed::ONE)?
            .checked_mul(day_weight(day, weekend_weight))?;
        let total = extra_by_day.entry(day).or_insert(Fixed::ZERO);
        *total = total.checked_add(extra)?;
    }

    let mut total = Fixed::ZERO;
    for day in first_day..=last_day {
        let day_start = u64::from(day).saturating_mul(NS_PER_DAY);
        let day_end = day_start.saturating_add(NS_PER_DAY);
        let inside = day_end.min(until_ns) - day_start.max(now_ns);
        let share = Fixed::from_ratio(i128::from(inside), i128::from(NS_PER_DAY))?;
        let extra = extra_by_day.get(&day).copied().unwrap_or(Fixed::ZERO);
        let day_total = day_weight(day, weekend_weight)
            .checked_mul(share)?
            .checked_add(extra)?;
        total = total.checked_add(day_total.max(Fixed::ZERO))?;
    }
    Ok(total)
}

/// `k_eff = k x global_k`. The staleness factor of section 3 joins in phase 2.
pub fn effective_multiplier(k: Fixed, global_k: Fixed) -> Result<Fixed, FixedError> {
    k.checked_mul(global_k)
}

fn mean(values: &[Fixed]) -> Result<Fixed, FixedError> {
    let mut sum = Fixed::ZERO;
    for value in values {
        sum = sum.checked_add(*value)?;
    }
    let count = i128::try_from(values.len()).map_err(|_| FixedError::Overflow)?;
    sum.checked_div_int(count)
}

#[cfg(test)]
mod tests {
    use core::slice;

    use shared::constants::MINUTE_NS;

    use super::{
        effective_multiplier, estimate, normalized_squared_returns, volatility_time,
        volatility_time_until, EWMA_SEED_RETURNS, LONG_RUN_MIN_RETURNS, MAX_VOLATILITY_TIME_DAYS,
    };
    use crate::risk::{
        calendar::{CalendarEvent, NS_PER_DAY},
        fixed::{Fixed, SCALE},
        history::PricePoint,
    };

    /// Monday 2026-11-09, as days since the epoch.
    const MONDAY: u32 = 20_766;

    fn fx(raw_fraction_of_one: i128) -> Fixed {
        Fixed::from_raw(raw_fraction_of_one)
    }

    #[test]
    fn volatility_time_to_a_moment_counts_shares_of_days_and_whole_events() {
        let fx_weekend = fx(300_000_000_000);
        let monday_noon = u64::from(MONDAY) * NS_PER_DAY + NS_PER_DAY / 2;
        let until = |days: u64| monday_noon + days * NS_PER_DAY;
        let time = |until_ns: u64, events: &[CalendarEvent]| {
            volatility_time_until(monday_noon, until_ns, fx_weekend, events).unwrap()
        };
        // Nothing is left at or after the moment itself.
        assert_eq!(time(monday_noon, &[]), Fixed::ZERO);
        assert_eq!(time(monday_noon - 1, &[]), Fixed::ZERO);
        // Half of Monday, then whole days.
        assert_eq!(time(monday_noon + NS_PER_DAY / 4, &[]), fx(SCALE / 4));
        assert_eq!(time(until(1), &[]), Fixed::ONE);
        // Monday noon to the next Monday noon: 5 weekdays and a weekend at 0.3.
        assert_eq!(time(until(7), &[]), fx(5_600_000_000_000));
        assert_eq!(
            volatility_time_until(monday_noon, until(7), Fixed::ONE, &[]).unwrap(),
            Fixed::from_int(7)
        );

        // An event of weight 3 on Wednesday adds two days in full, with no ramp; one before now,
        // or at or after the moment, adds nothing.
        let event = |time_ns: u64, weight: i64| CalendarEvent {
            id: 0,
            time_ns,
            weight: Fixed::from_int(weight),
            label: "event".to_owned(),
        };
        let wednesday = event(until(2), 3);
        assert_eq!(
            time(until(7), slice::from_ref(&wednesday)),
            fx(7_600_000_000_000)
        );
        assert_eq!(
            time(until(2), slice::from_ref(&wednesday)),
            Fixed::from_int(2)
        );
        assert_eq!(
            time(until(7), &[event(monday_noon - 1, 3)]),
            fx(5_600_000_000_000)
        );
        // On a Saturday the extra weight is scaled by the weekend's: 2 x 0.3.
        assert_eq!(time(until(7), &[event(until(5), 3)]), fx(6_200_000_000_000));
        // A holiday of weight 0 on Tuesday removes that day and no more.
        assert_eq!(
            time(until(7), &[event(until(1), 0), event(until(1), 0)]),
            fx(4_600_000_000_000)
        );

        // Beyond ten years the interval is refused instead of walked.
        assert!(volatility_time_until(0, u64::MAX, Fixed::ONE, &[]).is_err());
        let ten_years = u64::from(MAX_VOLATILITY_TIME_DAYS) * NS_PER_DAY;
        assert!(volatility_time_until(0, ten_years, Fixed::ONE, &[]).is_ok());
        assert!(volatility_time_until(0, ten_years + 1, Fixed::ONE, &[]).is_err());
    }

    #[test]
    fn returns_are_normalized_by_weekend_volatility_time() {
        // Friday -> Monday: Saturday and Sunday at 0.3, Monday at 1 => elapsed 1.6.
        let friday = MONDAY - 3;
        let points = [
            PricePoint {
                date: friday,
                price: Fixed::from_int(100),
            },
            PricePoint {
                date: MONDAY,
                price: Fixed::from_int(102),
            },
        ];
        let fx_weekend = fx(300_000_000_000);
        let fx_returns = normalized_squared_returns(&points, fx_weekend).unwrap();
        let crypto_returns = normalized_squared_returns(&points, Fixed::ONE).unwrap();

        // ln(1.02) = 0.019802627296..., squared = 0.000392143...
        let squared = Fixed::from_raw(1_020_000_000_000).ln().unwrap();
        let squared = squared.checked_mul(squared).unwrap();
        assert_eq!(
            fx_returns,
            vec![squared.checked_div(fx(1_600_000_000_000)).unwrap()]
        );
        assert_eq!(
            crypto_returns,
            vec![squared.checked_div(Fixed::from_int(3)).unwrap()]
        );
    }

    #[test]
    fn ewma_matches_hand_computation() {
        // 20 seed returns of 0.0001 and one of 0.0004, lambda 0.94:
        // variance = 0.94 x 0.0001 + 0.06 x 0.0004 = 0.000118
        let mut returns = vec![fx(SCALE / 10_000); EWMA_SEED_RETURNS];
        returns.push(fx(4 * SCALE / 10_000));
        let lambda = fx(940_000_000_000);
        let estimate = estimate(&returns, lambda, fx(750_000_000_000))
            .unwrap()
            .unwrap();
        assert_eq!(estimate.sigma_ewma, fx(118_000_000).sqrt().unwrap());
        assert_eq!(estimate.returns, 21);
        // 21 returns are far below LONG_RUN_MIN_RETURNS: no long run, no floor.
        assert!(estimate.is_provisional);
        assert_eq!(estimate.sigma_long_run, None);
        assert_eq!(estimate.sigma_used, None);
    }

    #[test]
    fn long_run_and_floor_are_published_with_enough_history() {
        // 249 returns of 0.0001 and a last one of 0.0004: the EWMA ends at
        // 0.94 x 0.0001 + 0.06 x 0.0004 = 0.000118, the long-run mean is 0.0253 / 250.
        let mut returns = vec![fx(SCALE / 10_000); LONG_RUN_MIN_RETURNS - 1];
        returns.push(fx(4 * SCALE / 10_000));
        let estimate = estimate(&returns, fx(940_000_000_000), fx(750_000_000_000))
            .unwrap()
            .unwrap();
        assert!(!estimate.is_provisional);
        assert_eq!(estimate.sigma_ewma, fx(118_000_000).sqrt().unwrap());
        let long_run_variance = fx(253 * SCALE / 10_000).checked_div_int(250).unwrap();
        assert_eq!(
            estimate.sigma_long_run,
            Some(long_run_variance.sqrt().unwrap())
        );
        // EWMA above 0.75 x long run: the floor does not bind.
        assert_eq!(estimate.sigma_used, Some(estimate.sigma_ewma));
    }

    #[test]
    fn floor_binds_after_a_calm_period() {
        // A volatile seed followed by a long calm stretch pulls EWMA well below the long-run level.
        let mut returns = vec![fx(SCALE / 100); EWMA_SEED_RETURNS];
        returns.extend(vec![fx(SCALE / 1_000_000); 300]);
        let floor_ratio = fx(750_000_000_000);
        let estimate = estimate(&returns, fx(940_000_000_000), floor_ratio)
            .unwrap()
            .unwrap();
        let floor = floor_ratio
            .checked_mul(estimate.sigma_long_run.unwrap())
            .unwrap();
        assert!(estimate.sigma_ewma < floor);
        assert_eq!(estimate.sigma_used, Some(floor));
    }

    #[test]
    fn too_few_returns_give_no_estimate() {
        let returns = vec![Fixed::ONE; EWMA_SEED_RETURNS];
        assert_eq!(estimate(&returns, Fixed::ONE, Fixed::ONE).unwrap(), None);
    }

    fn event(time_ns: u64, weight: i64) -> CalendarEvent {
        CalendarEvent {
            id: 0,
            time_ns,
            weight: Fixed::from_int(weight),
            label: "ECB".to_owned(),
        }
    }

    #[test]
    fn volatility_time_counts_weekends_and_ramps_events() {
        let monday_ns = u64::from(MONDAY) * NS_PER_DAY;
        let fx_weekend = fx(300_000_000_000);

        // Monday to Sunday: five weekdays at 1, two weekend days at 0.3.
        assert_eq!(
            volatility_time(monday_ns, 7, fx_weekend, &[]).unwrap(),
            fx(5_600_000_000_000)
        );

        let horizon_days = 2;
        let horizon_ns = 2 * NS_PER_DAY;
        let base = volatility_time(monday_ns, horizon_days, fx_weekend, &[]).unwrap();
        assert_eq!(base, Fixed::from_int(2));

        // Weight 3 on a weekday: extra = 2 x ramp.
        let at_edge = event(monday_ns + horizon_ns, 3);
        let halfway = event(monday_ns + horizon_ns / 2, 3);
        let now = event(monday_ns, 3);
        let past = event(monday_ns - 1, 3);
        let vt = |e: &CalendarEvent| {
            volatility_time(monday_ns, horizon_days, fx_weekend, slice::from_ref(e)).unwrap()
        };
        assert_eq!(
            vt(&at_edge),
            base,
            "an event at the horizon edge adds nothing"
        );
        assert_eq!(
            vt(&halfway),
            Fixed::from_int(3),
            "halfway adds half of the extra weight"
        );
        assert_eq!(
            vt(&now),
            Fixed::from_int(4),
            "an event now adds its full extra weight"
        );
        assert_eq!(vt(&past), base, "a past event adds nothing");
    }

    #[test]
    fn holidays_lower_their_own_day_and_never_below_zero() {
        let monday_ns = u64::from(MONDAY) * NS_PER_DAY;
        let three_days =
            |events: &[CalendarEvent]| volatility_time(monday_ns, 3, Fixed::ONE, events).unwrap();
        assert_eq!(three_days(&[]), Fixed::from_int(3));

        // One holiday (weight 0) today at full ramp removes today.
        assert_eq!(three_days(&[event(monday_ns, 0)]), Fixed::from_int(2));
        // Two holidays on the same day still remove only that day: each day clamps at zero.
        assert_eq!(
            three_days(&[event(monday_ns, 0), event(monday_ns, 0)]),
            Fixed::from_int(2)
        );
    }

    #[test]
    fn events_only_count_on_days_inside_the_horizon() {
        // Now is Monday 23:59; a 3-day horizon covers Monday, Tuesday and Wednesday. An event early
        // on Thursday falls within 72 hours of now but outside the counted days, so it adds
        // nothing.
        let now = u64::from(MONDAY) * NS_PER_DAY + NS_PER_DAY - MINUTE_NS;
        let thursday_early = u64::from(MONDAY + 3) * NS_PER_DAY + 30 * MINUTE_NS;
        assert_eq!(
            volatility_time(now, 3, Fixed::ONE, &[event(thursday_early, 5)]).unwrap(),
            Fixed::from_int(3)
        );
    }

    #[test]
    fn multipliers_compose_multiplicatively() {
        assert_eq!(
            effective_multiplier(fx(1_500_000_000_000), Fixed::from_int(2)).unwrap(),
            Fixed::from_int(3)
        );
    }
}
