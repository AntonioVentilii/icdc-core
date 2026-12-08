//! Stress library: the stress scenarios and the stressed periods of each underlying, and the loss
//! of a portfolio under the scenarios (`docs/risk/margin-model.md`, section 8;
//! `docs/plans/margin-stress-implementation.md`).
//!
//! A stress scenario is a historical extreme: a price move, applied in both directions, and the
//! rise of volatility that came with it. A stressed period is a stretch of the price history that
//! always belongs to the historical-simulation window. A stressed loss is computed when asked,
//! from the marks; nothing stores it. Nothing consumes the library yet: the default fund of
//! phase 5 of the design sizes itself on the scenarios, and the historical-simulation check of
//! phase 6 reads the periods.

use std::collections::BTreeMap;

use candid::{CandidType, Principal};
use serde::{Deserialize, Serialize};
use shared::types::{BalanceDomain, PayoffType, Series, SeriesId};

use crate::{
    api::risk::errors::{MarkError, RiskError, StressError},
    risk::{
        black76::{Black76, Black76Error, OptionKind},
        calendar::{day_of, MAX_LABEL_LEN},
        fixed::{Fixed, FixedError},
        index::index_underlying_of,
        marks::{Mark, MarkDetail, Marker},
        params::{STRESS_PRICE_MOVE_BOUNDS, STRESS_VOLATILITY_SHOCK_BOUNDS},
        state::RiskState,
        timelock::TimelockedAction,
    },
    types::trade::{LimitOrder, OrderId},
};

/// Maximum number of stress scenarios per underlying. Each one is revalued
/// [`CASES_PER_SCENARIO`] times for every series with an open position.
pub const MAX_STRESS_SCENARIOS_PER_UNDERLYING: usize = 16;

/// Maximum number of stressed periods per underlying.
pub const MAX_STRESSED_PERIODS_PER_UNDERLYING: usize = 16;

/// Maximum length of a stressed period, in days, both ends included.
pub const MAX_STRESSED_PERIOD_DAYS: u32 = 366;

/// Revaluations of one scenario: two directions, each with volatility unchanged and up.
pub const CASES_PER_SCENARIO: usize = 4;

/// A historical extreme of one underlying.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct StressScenario {
    pub id: u64,
    /// What happened, for example `BTC, 12 March 2020`.
    pub label: String,
    /// The day of the move, in days since the Unix epoch, so anyone can check it against the
    /// price history.
    pub date: u32,
    /// The size of the move as a fraction of the price. Applied down and up.
    pub price_move: Fixed,
    /// The relative rise of volatility that came with the move: `0.5` is half as much again.
    pub volatility_shock: Fixed,
}

/// Input of one new stress scenario.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewStressScenario {
    pub label: String,
    pub date: u32,
    pub price_move: Fixed,
    pub volatility_shock: Fixed,
}

/// A stretch of the price history that always belongs to the historical-simulation window, in
/// days since the Unix epoch, both ends included.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct StressedPeriod {
    pub id: u64,
    /// What happened, for example `March 2020`.
    pub label: String,
    pub from_date: u32,
    pub to_date: u32,
}

/// Input of one new stressed period.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewStressedPeriod {
    pub label: String,
    pub from_date: u32,
    pub to_date: u32,
}

/// Everything the stress library persists. Stored as the optional `stress` field of `RiskState`,
/// so a phase-3 blob decodes without it.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct StressState {
    /// The stress scenarios of each underlying, in the order they were added.
    pub scenarios: BTreeMap<String, Vec<StressScenario>>,
    /// The stressed periods of each underlying, oldest first.
    pub periods: BTreeMap<String, Vec<StressedPeriod>>,
    /// The id of the next scenario or period.
    pub next_id: u64,
}

/// Which way a scenario moves the price.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Down,
    Up,
}

/// What a scenario does to volatility.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VolatilityState {
    Unchanged,
    Up,
}

/// One revaluation of a scenario.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StressCase {
    pub scenario_id: u64,
    pub direction: Direction,
    pub volatility: VolatilityState,
}

/// What a case multiplies: the price, and the total standard deviation of an option.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Shock {
    price_factor: Fixed,
    stdev_factor: Fixed,
}

impl StressScenario {
    /// The cases of this scenario, in a fixed order: down then up, each with volatility unchanged
    /// then up.
    fn cases(&self) -> Result<[(StressCase, Shock); CASES_PER_SCENARIO], FixedError> {
        let down = Fixed::ONE.checked_sub(self.price_move)?;
        let up = Fixed::ONE.checked_add(self.price_move)?;
        let shocked = Fixed::ONE.checked_add(self.volatility_shock)?;
        let case = |direction, price_factor, volatility, stdev_factor| {
            (
                StressCase {
                    scenario_id: self.id,
                    direction,
                    volatility,
                },
                Shock {
                    price_factor,
                    stdev_factor,
                },
            )
        };
        Ok([
            case(
                Direction::Down,
                down,
                VolatilityState::Unchanged,
                Fixed::ONE,
            ),
            case(Direction::Down, down, VolatilityState::Up, shocked),
            case(Direction::Up, up, VolatilityState::Unchanged, Fixed::ONE),
            case(Direction::Up, up, VolatilityState::Up, shocked),
        ])
    }
}

/// What one contract of a series is revalued from.
#[derive(Clone, Copy, Debug)]
enum Valuation {
    /// The mark follows the price: a move of the index moves the mark by the same fraction, so
    /// the basis the book shows stays the same share of the forward.
    Linear { mark: Fixed },
    /// Black-76 on the shocked forward, at the strike, the discount and the time of the mark.
    Option {
        mark: Fixed,
        kind: OptionKind,
        forward: Fixed,
        strike: Fixed,
        discount: Fixed,
        /// The total standard deviation the mark uses.
        stdev: Fixed,
    },
}

impl Valuation {
    fn of(series: &Series, mark: &Mark) -> Result<Self, StressError> {
        let MarkDetail::Option {
            volatility,
            volatility_time,
            discount,
        } = mark.detail
        else {
            return Ok(Self::Linear { mark: mark.mark });
        };
        let kind = match series.payoff_type {
            PayoffType::Call => OptionKind::Call,
            PayoffType::Put => OptionKind::Put,
            PayoffType::Linear | PayoffType::Binary | PayoffType::Categorical => {
                return Err(no_mark(series, MarkError::NoMarkForPayoff))
            }
        };
        let strike = series
            .strike
            .as_ref()
            .ok_or_else(|| no_mark(series, MarkError::MissingStrike))?;
        Ok(Self::Option {
            mark: mark.mark,
            kind,
            forward: mark.forward,
            strike: Fixed::from_decimal(&strike.decimal).map_err(arithmetic)?,
            discount,
            stdev: volatility
                .checked_mul(volatility_time.sqrt().map_err(arithmetic)?)
                .map_err(arithmetic)?,
        })
    }

    /// What one long contract gains under `shock`: its value there less its mark.
    fn pnl(&self, shock: Shock) -> Result<Fixed, StressError> {
        match *self {
            Self::Linear { mark } => mark
                .checked_mul(shock.price_factor)
                .and_then(|stressed| stressed.checked_sub(mark))
                .map_err(arithmetic),
            Self::Option {
                mark,
                kind,
                forward,
                strike,
                discount,
                stdev,
            } => {
                let stressed = || {
                    Black76::new(
                        kind,
                        forward.checked_mul(shock.price_factor)?,
                        strike,
                        discount,
                    )?
                    .price(stdev.checked_mul(shock.stdev_factor)?)
                };
                let stressed: Result<Fixed, Black76Error> = stressed();
                stressed
                    .map_err(|error| StressError::ArithmeticError(format!("{error:?}")))?
                    .checked_sub(mark)
                    .map_err(arithmetic)
            }
        }
    }
}

fn arithmetic(error: FixedError) -> StressError {
    StressError::ArithmeticError(error.to_string())
}

fn no_mark(series: &Series, reason: MarkError) -> StressError {
    StressError::NoMark {
        series_id: series.series_id.clone(),
        reason,
    }
}

/// `value` for `qty` contracts.
fn times(value: Fixed, qty: i128) -> Result<Fixed, FixedError> {
    value
        .raw()
        .checked_mul(qty)
        .map(Fixed::from_raw)
        .ok_or(FixedError::Overflow)
}

/// The profit or loss of the positions on one underlying under one case, in USD.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CasePnl {
    pub case: StressCase,
    pub pnl: Fixed,
}

/// The positions on one underlying under every case of its scenarios.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UnderlyingStress {
    /// One entry per case, scenarios in the order of the list. Empty when no position is left to
    /// revalue.
    pub cases: Vec<CasePnl>,
    /// Series with a position that have expired: they settle against the fixing and no move of
    /// the market after expiry changes what they pay, so they add nothing to any case.
    pub expired: Vec<SeriesId>,
}

impl UnderlyingStress {
    /// The case with the lowest profit or loss; the first of them when several tie.
    #[must_use]
    pub fn worst(&self) -> Option<&CasePnl> {
        self.cases
            .iter()
            .reduce(|worst, case| if case.pnl < worst.pnl { case } else { worst })
    }

    /// The stressed loss: what the worst case loses, zero when every case gains.
    pub fn loss(&self) -> Result<Fixed, FixedError> {
        let lowest = self.worst().map_or(Fixed::ZERO, |case| case.pnl);
        Ok(Fixed::ZERO.checked_sub(lowest)?.max(Fixed::ZERO))
    }
}

/// The stressed loss of a portfolio in one balance domain, by underlying. An underlying with a
/// position that cannot be revalued answers with the reason, never with a figure.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PortfolioStress {
    pub underlyings: BTreeMap<String, Result<UnderlyingStress, StressError>>,
}

impl PortfolioStress {
    /// The sum of the stressed losses of the underlyings: their worst cases are taken together,
    /// since positions on different underlyings never offset. Fails with the reason of the first
    /// underlying that has no answer.
    pub fn loss(&self) -> Result<Fixed, StressError> {
        self.underlyings
            .values()
            .try_fold(Fixed::ZERO, |total, stress| {
                let loss = stress.as_ref().map_err(Clone::clone)?.loss();
                loss.and_then(|loss| total.checked_add(loss))
                    .map_err(arithmetic)
            })
    }
}

/// Computes stressed losses at one time, from one state and the resting orders, read once. The
/// mark of a series is taken from a [`Marker`], so a stressed loss starts from the mark the
/// clearing publishes.
pub struct Stresser<'a> {
    state: &'a RiskState,
    marker: Marker<'a>,
    now_ns: u64,
}

impl<'a> Stresser<'a> {
    #[must_use]
    pub fn new(state: &'a RiskState, orders: &BTreeMap<OrderId, LimitOrder>, now_ns: u64) -> Self {
        Self {
            state,
            marker: Marker::new(state, orders, now_ns),
            now_ns,
        }
    }

    /// The stressed loss of `holdings` (a series and the signed number of contracts held, long
    /// positive) on the series of `domain`.
    ///
    /// Left out: holdings of nothing, holdings in another balance domain, and `Binary` and
    /// `Categorical` series, which stay fully collateralized (section 4 of the design). The
    /// `Social` domain moves no cash, so its portfolio is empty. Fails as a whole only when a
    /// holding names a series the clearing does not know, since its balance domain is then
    /// unknown.
    pub fn portfolio(
        &mut self,
        series: &BTreeMap<SeriesId, Series>,
        domain: BalanceDomain,
        holdings: &[(SeriesId, i128)],
    ) -> Result<PortfolioStress, StressError> {
        let mut groups: BTreeMap<String, Vec<(&Series, i128)>> = BTreeMap::new();
        for (series_id, qty) in holdings {
            let held = series
                .get(series_id)
                .ok_or_else(|| StressError::UnknownSeries(series_id.clone()))?;
            let margined = matches!(
                held.payoff_type,
                PayoffType::Linear | PayoffType::Call | PayoffType::Put
            );
            if *qty == 0
                || !margined
                || held.balance_domain != domain
                || domain == BalanceDomain::Social
            {
                continue;
            }
            // A series whose underlying maps to no index is grouped under its own name, where
            // its mark answers with the reason.
            let underlying =
                index_underlying_of(&held.underlying).unwrap_or_else(|| held.underlying.clone());
            groups.entry(underlying).or_default().push((held, *qty));
        }
        Ok(PortfolioStress {
            underlyings: groups
                .into_iter()
                .map(|(underlying, positions)| {
                    let stress = self.underlying(&underlying, &positions);
                    (underlying, stress)
                })
                .collect(),
        })
    }

    /// The positions on one underlying under every case of its scenarios.
    fn underlying(
        &mut self,
        underlying: &str,
        positions: &[(&Series, i128)],
    ) -> Result<UnderlyingStress, StressError> {
        let (expired, live): (Vec<_>, Vec<_>) = positions
            .iter()
            .copied()
            .partition(|(series, _)| self.now_ns >= series.expiry_ns);
        let expired = expired
            .into_iter()
            .map(|(series, _)| series.series_id.clone())
            .collect();
        if live.is_empty() {
            return Ok(UnderlyingStress {
                cases: vec![],
                expired,
            });
        }
        let scenarios = self.state.stress_scenarios(underlying);
        if scenarios.is_empty() {
            return Err(StressError::NoScenarios(underlying.to_owned()));
        }
        let mut cases = Vec::with_capacity(scenarios.len() * CASES_PER_SCENARIO);
        for scenario in scenarios {
            cases.extend(scenario.cases().map_err(arithmetic)?);
        }
        let mut pnls = vec![Fixed::ZERO; cases.len()];
        for (series, qty) in live {
            let mark = self
                .marker
                .mark(series)
                .map_err(|reason| no_mark(series, reason))?;
            let valuation = Valuation::of(series, &mark)?;
            for (pnl, (_, shock)) in pnls.iter_mut().zip(&cases) {
                let position = times(valuation.pnl(*shock)?, qty).map_err(arithmetic)?;
                *pnl = pnl.checked_add(position).map_err(arithmetic)?;
            }
        }
        Ok(UnderlyingStress {
            cases: cases
                .into_iter()
                .zip(pnls)
                .map(|((case, _), pnl)| CasePnl { case, pnl })
                .collect(),
            expired,
        })
    }
}

fn check_label(label: &str) -> Result<(), RiskError> {
    if label.trim().is_empty() || label.chars().count() > MAX_LABEL_LEN {
        return Err(RiskError::InvalidParameter {
            parameter: "label".to_owned(),
            reason: format!("between 1 and {MAX_LABEL_LEN} characters"),
        });
    }
    Ok(())
}

/// Rejects a day after today: the library holds history, not forecasts.
fn check_not_in_the_future(parameter: &str, date: u32, now_ns: u64) -> Result<(), RiskError> {
    if date > day_of(now_ns) {
        return Err(RiskError::InvalidParameter {
            parameter: parameter.to_owned(),
            reason: "is in the future".to_owned(),
        });
    }
    Ok(())
}

fn check_room(count: usize, cap: usize, what: &str, underlying: &str) -> Result<(), RiskError> {
    if count >= cap {
        return Err(RiskError::LimitReached(format!("{what} for {underlying}")));
    }
    Ok(())
}

/// Takes `entry` out of `list`, or says that it is no longer there.
fn remove_entry<T: PartialEq>(list: Option<&mut Vec<T>>, entry: &T) -> Result<(), RiskError> {
    let gone = || RiskError::ActionNoLongerValid("the entry is no longer in the list".to_owned());
    let list = list.ok_or_else(gone)?;
    let position = list
        .iter()
        .position(|held| held == entry)
        .ok_or_else(gone)?;
    list.remove(position);
    Ok(())
}

impl RiskState {
    /// The stress scenarios of an underlying, in the order they were added.
    #[must_use]
    pub fn stress_scenarios(&self, underlying: &str) -> &[StressScenario] {
        self.stress
            .as_ref()
            .and_then(|stress| stress.scenarios.get(underlying))
            .map_or(&[][..], Vec::as_slice)
    }

    /// The stressed periods of an underlying, oldest first.
    #[must_use]
    pub fn stressed_periods(&self, underlying: &str) -> &[StressedPeriod] {
        self.stress
            .as_ref()
            .and_then(|stress| stress.periods.get(underlying))
            .map_or(&[][..], Vec::as_slice)
    }

    fn stress_state_mut(&mut self) -> &mut StressState {
        self.stress.get_or_insert_with(StressState::default)
    }

    fn next_stress_id(&mut self) -> u64 {
        let stress = self.stress_state_mut();
        let id = stress.next_id;
        stress.next_id += 1;
        id
    }

    /// Adds a stress scenario to an underlying, at once: one more scenario can only raise a
    /// stressed loss. Returns its id.
    pub fn add_stress_scenario(
        &mut self,
        raw_underlying: &str,
        new: NewStressScenario,
        caller: Principal,
        now_ns: u64,
    ) -> Result<u64, RiskError> {
        let underlying = self.known_underlying(raw_underlying)?;
        check_label(&new.label)?;
        check_not_in_the_future("date", new.date, now_ns)?;
        STRESS_PRICE_MOVE_BOUNDS.check("price_move", new.price_move)?;
        STRESS_VOLATILITY_SHOCK_BOUNDS.check("volatility_shock", new.volatility_shock)?;
        let existing = self.stress_scenarios(&underlying);
        if existing.iter().any(|held| {
            held.date == new.date
                && held.price_move == new.price_move
                && held.volatility_shock == new.volatility_shock
        }) {
            return Err(RiskError::InvalidParameter {
                parameter: "scenario".to_owned(),
                reason: "the underlying already has this scenario".to_owned(),
            });
        }
        check_room(
            existing.len(),
            MAX_STRESS_SCENARIOS_PER_UNDERLYING,
            "stress scenarios",
            &underlying,
        )?;
        let scenario = StressScenario {
            id: self.next_stress_id(),
            label: new.label,
            date: new.date,
            price_move: new.price_move,
            volatility_shock: new.volatility_shock,
        };
        self.audit(
            caller,
            now_ns,
            format!("added to {underlying} the stress scenario {scenario:?}"),
        );
        let id = scenario.id;
        self.stress_state_mut()
            .scenarios
            .entry(underlying)
            .or_default()
            .push(scenario);
        Ok(id)
    }

    /// Proposes taking a stress scenario out of an underlying's list, which can lower a stressed
    /// loss and so waits behind the timelock. Returns the id of the pending action.
    pub fn propose_stress_scenario_removal(
        &mut self,
        raw_underlying: &str,
        scenario_id: u64,
        caller: Principal,
        now_ns: u64,
    ) -> Result<u64, RiskError> {
        let underlying = self.known_underlying(raw_underlying)?;
        let scenario = self
            .stress_scenarios(&underlying)
            .iter()
            .find(|held| held.id == scenario_id)
            .cloned()
            .ok_or(RiskError::StressEntryNotFound(scenario_id))?;
        let action = TimelockedAction::RemoveStressScenario {
            underlying,
            scenario,
        };
        Ok(self.propose(action, caller, now_ns)?.id)
    }

    /// Executes a pending removal of a stress scenario.
    pub(super) fn apply_stress_scenario_removal(
        &mut self,
        underlying: &str,
        scenario: &StressScenario,
    ) -> Result<(), RiskError> {
        remove_entry(
            self.stress_state_mut().scenarios.get_mut(underlying),
            scenario,
        )
    }

    /// Adds a stressed period to an underlying, at once: one more period only adds stressed
    /// observations to the check. Periods of one underlying never overlap, so no day counts
    /// twice. Returns its id.
    pub fn add_stressed_period(
        &mut self,
        raw_underlying: &str,
        new: NewStressedPeriod,
        caller: Principal,
        now_ns: u64,
    ) -> Result<u64, RiskError> {
        let underlying = self.known_underlying(raw_underlying)?;
        check_label(&new.label)?;
        let invalid = |reason: String| RiskError::InvalidParameter {
            parameter: "period".to_owned(),
            reason,
        };
        if new.from_date > new.to_date {
            return Err(invalid("it ends before it starts".to_owned()));
        }
        if new.to_date - new.from_date >= MAX_STRESSED_PERIOD_DAYS {
            return Err(invalid(format!("at most {MAX_STRESSED_PERIOD_DAYS} days")));
        }
        check_not_in_the_future("to_date", new.to_date, now_ns)?;
        let existing = self.stressed_periods(&underlying);
        if let Some(held) = existing
            .iter()
            .find(|held| new.from_date <= held.to_date && held.from_date <= new.to_date)
        {
            return Err(invalid(format!("it overlaps period {}", held.id)));
        }
        check_room(
            existing.len(),
            MAX_STRESSED_PERIODS_PER_UNDERLYING,
            "stressed periods",
            &underlying,
        )?;
        let period = StressedPeriod {
            id: self.next_stress_id(),
            label: new.label,
            from_date: new.from_date,
            to_date: new.to_date,
        };
        self.audit(
            caller,
            now_ns,
            format!("added to {underlying} the stressed period {period:?}"),
        );
        let id = period.id;
        let periods = self
            .stress_state_mut()
            .periods
            .entry(underlying)
            .or_default();
        periods.push(period);
        periods.sort_by_key(|held| held.from_date);
        Ok(id)
    }

    /// Proposes taking a stressed period out of an underlying's list, which takes stressed
    /// observations away from the check and so waits behind the timelock. Returns the id of the
    /// pending action.
    pub fn propose_stressed_period_removal(
        &mut self,
        raw_underlying: &str,
        period_id: u64,
        caller: Principal,
        now_ns: u64,
    ) -> Result<u64, RiskError> {
        let underlying = self.known_underlying(raw_underlying)?;
        let period = self
            .stressed_periods(&underlying)
            .iter()
            .find(|held| held.id == period_id)
            .cloned()
            .ok_or(RiskError::StressEntryNotFound(period_id))?;
        let action = TimelockedAction::RemoveStressedPeriod { underlying, period };
        Ok(self.propose(action, caller, now_ns)?.id)
    }

    /// Executes a pending removal of a stressed period.
    pub(super) fn apply_stressed_period_removal(
        &mut self,
        underlying: &str,
        period: &StressedPeriod,
    ) -> Result<(), RiskError> {
        remove_entry(self.stress_state_mut().periods.get_mut(underlying), period)
    }

    /// How many points of the active price history of `underlying` fall in `period`.
    #[must_use]
    pub fn stressed_period_points(&self, underlying: &str, period: &StressedPeriod) -> usize {
        self.histories.get(underlying).map_or(0, |history| {
            history.range(period.from_date, period.to_date).len()
        })
    }
}

#[cfg(test)]
mod tests {
    use core::slice;
    use std::collections::{BTreeMap, BTreeSet};

    use candid::{decode_one, encode_one, CandidType, Principal};
    use shared::types::{BalanceDomain, PayoffType, Series, SeriesId};

    use super::{
        CasePnl, Direction, NewStressScenario, NewStressedPeriod, PortfolioStress, StressCase,
        StressScenario, StressedPeriod, Stresser, UnderlyingStress, VolatilityState,
        MAX_STRESSED_PERIODS_PER_UNDERLYING, MAX_STRESSED_PERIOD_DAYS,
        MAX_STRESS_SCENARIOS_PER_UNDERLYING,
    };
    use crate::{
        api::risk::errors::{MarkError, RiskError, StressError},
        risk::{
            black76::{Black76, OptionKind},
            calendar::{CalendarEvent, NS_PER_DAY},
            fixed::Fixed,
            history::{HistoryUpload, PriceHistory},
            index::PriceState,
            marks::{
                tests::{admin, not_controller, percent, series, state, with_history, NOW},
                MarkDetail, MarkState, Marker,
            },
            params::{
                GlobalRiskParams, UnderlyingRiskParams, DEFAULT_TIMELOCK_DURATION_NS, YEAR_NS,
            },
            state::{RiskAuditEntry, RiskState},
            timelock::{PendingAction, TimelockedAction},
        },
    };

    const AFTER: u64 = NOW + DEFAULT_TIMELOCK_DURATION_NS;
    /// The day of `NOW`.
    const TODAY: u32 = 20_766;
    /// 12 March 2020.
    const BLACK_THURSDAY: u32 = 18_333;
    const SETTLEMENT: BalanceDomain = BalanceDomain::Settlement;

    fn scenario(price_move: i128, volatility_shock: i128) -> NewStressScenario {
        NewStressScenario {
            label: "BTC, 12 March 2020".to_owned(),
            date: BLACK_THURSDAY,
            price_move: percent(price_move),
            volatility_shock: percent(volatility_shock),
        }
    }

    fn period(from_date: u32, to_date: u32) -> NewStressedPeriod {
        NewStressedPeriod {
            label: "March 2020".to_owned(),
            from_date,
            to_date,
        }
    }

    /// The marks fixture (BTC at 100,000, USD at 4%, a daily volatility of about 1%) with one
    /// scenario: 40% either way, volatility half as much again.
    fn stressed_state() -> RiskState {
        let mut state = with_history(state());
        state
            .add_stress_scenario("btc", scenario(40, 50), admin(), NOW)
            .unwrap();
        state
    }

    fn known(all: &[&Series]) -> BTreeMap<SeriesId, Series> {
        all.iter()
            .map(|series| (series.series_id.clone(), (*series).clone()))
            .collect()
    }

    fn stress(state: &RiskState, held: &[(&Series, i128)]) -> PortfolioStress {
        let all: Vec<&Series> = held.iter().map(|(series, _)| *series).collect();
        let holdings: Vec<(SeriesId, i128)> = held
            .iter()
            .map(|(series, qty)| (series.series_id.clone(), *qty))
            .collect();
        Stresser::new(state, &BTreeMap::new(), NOW)
            .portfolio(&known(&all), SETTLEMENT, &holdings)
            .unwrap()
    }

    fn btc(stress: &PortfolioStress) -> &UnderlyingStress {
        stress.underlyings["BTC"].as_ref().unwrap()
    }

    fn pnls(stress: &UnderlyingStress) -> Vec<Fixed> {
        stress.cases.iter().map(|case| case.pnl).collect()
    }

    fn forward_in(id: &str, years: u64) -> Series {
        series(id, PayoffType::Linear, None, NOW + years * YEAR_NS)
    }

    fn assert_close(actual: Fixed, expected: Fixed, tolerance_raw: i128) {
        let gap = actual.checked_sub(expected).unwrap().raw().abs();
        assert!(gap <= tolerance_raw, "{actual} against {expected}");
    }

    #[test]
    fn a_scenario_is_revalued_down_and_up_with_volatility_unchanged_and_up() {
        let state = stressed_state();
        let id = state.stress_scenarios("BTC")[0].id;
        let result = stress(&state, &[(&forward_in("forward", 1), 1)]);
        let cases: Vec<StressCase> = btc(&result).cases.iter().map(|case| case.case).collect();
        let case = |direction, volatility| StressCase {
            scenario_id: id,
            direction,
            volatility,
        };
        assert_eq!(
            cases,
            [
                case(Direction::Down, VolatilityState::Unchanged),
                case(Direction::Down, VolatilityState::Up),
                case(Direction::Up, VolatilityState::Unchanged),
                case(Direction::Up, VolatilityState::Up),
            ]
        );
    }

    #[test]
    fn a_linear_position_moves_with_its_mark() {
        let state = stressed_state();
        // The one-year forward is marked at 104,000: 40% of it is 41,600 a contract.
        let long = stress(&state, &[(&forward_in("forward", 1), 3)]);
        let lost = Fixed::from_int(-124_800);
        let gained = Fixed::from_int(124_800);
        assert_eq!(pnls(btc(&long)), [lost, lost, gained, gained]);
        assert_eq!(btc(&long).loss().unwrap(), gained);
        assert_eq!(
            btc(&long).worst().unwrap().case.direction,
            Direction::Down,
            "a long loses when the price falls"
        );
        assert_eq!(long.loss().unwrap(), gained);

        let short = stress(&state, &[(&forward_in("forward", 1), -3)]);
        assert_eq!(pnls(btc(&short)), [gained, gained, lost, lost]);
        assert_eq!(btc(&short).worst().unwrap().case.direction, Direction::Up);
        assert_eq!(short.loss().unwrap(), gained);
    }

    #[test]
    fn positions_on_one_underlying_offset() {
        let state = stressed_state();
        // Long 3 at 104,000 and short 2 of the two-year forward at 108,000:
        // down, 3 x -41,600 + 2 x 43,200 = -38,400; up, the opposite.
        let near = forward_in("near", 1);
        let far = forward_in("far", 2);
        let result = stress(&state, &[(&near, 3), (&far, -2)]);
        let lost = Fixed::from_int(-38_400);
        let gained = Fixed::from_int(38_400);
        assert_eq!(pnls(btc(&result)), [lost, lost, gained, gained]);
        assert_eq!(result.loss().unwrap(), gained);

        // A flat book loses nothing in any case.
        let flat = stress(&state, &[(&near, 2), (&near, -2)]);
        assert_eq!(pnls(btc(&flat)), [Fixed::ZERO; 4]);
        assert_eq!(flat.loss().unwrap(), Fixed::ZERO);
    }

    #[test]
    fn several_scenarios_give_four_cases_each_and_the_worst_sets_the_loss() {
        let mut state = stressed_state();
        state
            .add_stress_scenario("BTC", scenario(60, 0), admin(), NOW)
            .unwrap();
        let result = stress(&state, &[(&forward_in("forward", 1), 1)]);
        let stressed = btc(&result);
        assert_eq!(stressed.cases.len(), 8);
        // 60% of 104,000.
        assert_eq!(stressed.loss().unwrap(), Fixed::from_int(62_400));
        assert_eq!(
            stressed.worst().unwrap().case.scenario_id,
            state.stress_scenarios("BTC")[1].id
        );
    }

    /// What the mark of an option is computed from, read back from the mark itself.
    struct Marked {
        mark: Fixed,
        forward: Fixed,
        discount: Fixed,
        stdev: Fixed,
    }

    fn marked(state: &RiskState, option: &Series) -> Marked {
        let mark = Marker::new(state, &BTreeMap::new(), NOW)
            .mark(option)
            .unwrap();
        let MarkDetail::Option {
            volatility,
            volatility_time,
            discount,
        } = mark.detail
        else {
            panic!("not an option mark");
        };
        Marked {
            mark: mark.mark,
            forward: mark.forward,
            discount,
            stdev: volatility
                .checked_mul(volatility_time.sqrt().unwrap())
                .unwrap(),
        }
    }

    #[test]
    fn an_option_is_repriced_with_black_76_on_the_shocked_forward_and_volatility() {
        let state = stressed_state();
        let expiry = NOW + 30 * NS_PER_DAY;
        let strike = Fixed::from_int(102_000);
        for (payoff, kind) in [
            (PayoffType::Call, OptionKind::Call),
            (PayoffType::Put, OptionKind::Put),
        ] {
            let option = series("option", payoff, Some(102_000), expiry);
            let base = marked(&state, &option);
            let priced = |price_factor: i128, stdev_factor: i128| {
                Black76::new(
                    kind,
                    base.forward.checked_mul(percent(price_factor)).unwrap(),
                    strike,
                    base.discount,
                )
                .unwrap()
                .price(base.stdev.checked_mul(percent(stdev_factor)).unwrap())
                .unwrap()
                .checked_sub(base.mark)
                .unwrap()
            };
            let expected = [
                priced(60, 100),
                priced(60, 150),
                priced(140, 100),
                priced(140, 150),
            ];
            assert_eq!(pnls(btc(&stress(&state, &[(&option, 1)]))), expected);
            // Five contracts short: five times the opposite.
            let short: Vec<Fixed> = expected
                .iter()
                .map(|pnl| Fixed::from_raw(pnl.raw() * -5))
                .collect();
            assert_eq!(pnls(btc(&stress(&state, &[(&option, -5)]))), short);
        }
    }

    #[test]
    fn an_option_far_from_the_strike_is_worth_nothing_or_its_intrinsic_value() {
        let state = stressed_state();
        let expiry = NOW + 30 * NS_PER_DAY;
        let strike = Fixed::from_int(102_000);
        // A thousandth of a dollar: the time value left six standard deviations from the strike.
        let tolerance = 1_000_000_000;

        // A call 40% below its strike is worthless, so a long loses its mark and no more. 40%
        // above, it is worth the discounted forward less the strike.
        let call = series("call", PayoffType::Call, Some(102_000), expiry);
        let base = marked(&state, &call);
        let long = stress(&state, &[(&call, 1)]);
        let exercised = |forward_percent: i128| {
            base.discount
                .checked_mul(
                    base.forward
                        .checked_mul(percent(forward_percent))
                        .unwrap()
                        .checked_sub(strike)
                        .unwrap(),
                )
                .unwrap()
        };
        let lost = Fixed::ZERO.checked_sub(base.mark).unwrap();
        assert_close(pnls(btc(&long))[0], lost, tolerance);
        assert_close(
            pnls(btc(&long))[2],
            exercised(140).checked_sub(base.mark).unwrap(),
            tolerance,
        );
        assert_close(btc(&long).loss().unwrap(), base.mark, tolerance);
        assert!(
            btc(&long).loss().unwrap() <= base.mark,
            "a long option never loses more than its mark"
        );

        // The seller of a put loses when the price falls: the put is then worth the strike less
        // the forward, discounted.
        let put = series("put", PayoffType::Put, Some(102_000), expiry);
        let base = marked(&state, &put);
        let short = stress(&state, &[(&put, -2)]);
        let owed = Fixed::ZERO.checked_sub(exercised(60)).unwrap();
        let expected_loss = Fixed::from_raw(owed.checked_sub(base.mark).unwrap().raw() * 2);
        assert_close(btc(&short).loss().unwrap(), expected_loss, 2 * tolerance);
        assert_eq!(btc(&short).worst().unwrap().case.direction, Direction::Down);
    }

    #[test]
    fn more_volatility_is_worth_more_to_the_holder_of_an_option() {
        let state = stressed_state();
        // At the forward: the price depends on the volatility most.
        let forward = marked(
            &state,
            &series(
                "probe",
                PayoffType::Call,
                Some(100_000),
                NOW + 30 * NS_PER_DAY,
            ),
        )
        .forward;
        let strike = u128::try_from(forward.raw() * 140 / 100 / 1_000_000_000_000).unwrap();
        let call = series(
            "call",
            PayoffType::Call,
            Some(strike),
            NOW + 30 * NS_PER_DAY,
        );
        let long = stress(&state, &[(&call, 1)]);
        let [_, _, up, up_with_volatility] = pnls(btc(&long))[..] else {
            panic!("four cases");
        };
        assert!(up_with_volatility > up);
        let short = stress(&state, &[(&call, -1)]);
        assert_eq!(
            short.underlyings["BTC"]
                .as_ref()
                .unwrap()
                .worst()
                .unwrap()
                .case,
            StressCase {
                scenario_id: state.stress_scenarios("BTC")[0].id,
                direction: Direction::Up,
                volatility: VolatilityState::Up,
            }
        );
    }

    #[test]
    fn an_empty_portfolio_loses_nothing() {
        let state = stressed_state();
        let empty = stress(&state, &[]);
        assert!(empty.underlyings.is_empty());
        assert_eq!(empty.loss().unwrap(), Fixed::ZERO);
    }

    #[test]
    fn holdings_outside_the_model_or_the_domain_are_left_out() {
        let state = stressed_state();
        let forward = forward_in("forward", 1);
        let binary = series("binary", PayoffType::Binary, Some(100_000), NOW + YEAR_NS);
        let mut playground = forward_in("playground", 1);
        playground.balance_domain = BalanceDomain::Playground;
        let result = stress(&state, &[(&forward, 0), (&binary, 5), (&playground, 5)]);
        assert!(result.underlyings.is_empty());

        // The same holdings, asked for the other domain.
        let all = known(&[&forward, &binary, &playground]);
        let holdings = [(playground.series_id.clone(), 5)];
        let mut stresser = Stresser::new(&state, &BTreeMap::new(), NOW);
        let in_playground = stresser
            .portfolio(&all, BalanceDomain::Playground, &holdings)
            .unwrap();
        assert_eq!(
            in_playground.loss().unwrap(),
            Fixed::from_int(5 * 41_600),
            "five contracts at 104,000, 40% down"
        );

        // The Social domain moves no cash.
        let mut social = forward_in("social", 1);
        social.balance_domain = BalanceDomain::Social;
        let holdings = [(social.series_id.clone(), 5)];
        let in_social = stresser
            .portfolio(&known(&[&social]), BalanceDomain::Social, &holdings)
            .unwrap();
        assert!(in_social.underlyings.is_empty());
    }

    #[test]
    fn an_expired_series_is_listed_and_adds_nothing() {
        let state = stressed_state();
        let live = forward_in("live", 1);
        let expired = series("expired", PayoffType::Linear, None, NOW);
        let result = stress(&state, &[(&live, 1), (&expired, 100)]);
        assert_eq!(btc(&result).expired, slice::from_ref(&expired.series_id));
        assert_eq!(result.loss().unwrap(), Fixed::from_int(41_600));

        // Alone, it needs neither a scenario nor a mark.
        let bare = RiskState::default();
        let result = stress(&bare, &[(&expired, 100)]);
        assert_eq!(
            btc(&result),
            &UnderlyingStress {
                cases: vec![],
                expired: vec![expired.series_id.clone()],
            }
        );
        assert_eq!(btc(&result).worst(), None::<&CasePnl>);
        assert_eq!(result.loss().unwrap(), Fixed::ZERO);
    }

    #[test]
    fn a_position_that_cannot_be_revalued_answers_with_the_reason() {
        // No scenario for the underlying.
        let without_scenarios = with_history(state());
        let forward = forward_in("forward", 1);
        let result = stress(&without_scenarios, &[(&forward, 1)]);
        let no_scenarios = StressError::NoScenarios("BTC".to_owned());
        assert_eq!(result.underlyings["BTC"], Err(no_scenarios.clone()));
        assert_eq!(result.loss(), Err(no_scenarios));

        // No mark: without history an option has no volatility. The forward next to it does not
        // rescue the underlying.
        let mut without_history = state();
        without_history
            .add_stress_scenario("BTC", scenario(40, 50), admin(), NOW)
            .unwrap();
        let call = series(
            "call",
            PayoffType::Call,
            Some(100_000),
            NOW + 30 * NS_PER_DAY,
        );
        let result = stress(&without_history, &[(&call, 1), (&forward, 1)]);
        let no_mark = StressError::NoMark {
            series_id: call.series_id.clone(),
            reason: MarkError::VolatilityUnavailable("BTC".to_owned()),
        };
        assert_eq!(result.underlyings["BTC"], Err(no_mark.clone()));
        assert_eq!(result.loss(), Err(no_mark));

        // An option without a strike has no mark either.
        let state = stressed_state();
        let strikeless = series("strikeless", PayoffType::Put, None, NOW + 30 * NS_PER_DAY);
        assert_eq!(
            stress(&state, &[(&strikeless, 1)]).underlyings["BTC"],
            Err(StressError::NoMark {
                series_id: strikeless.series_id.clone(),
                reason: MarkError::MissingStrike,
            })
        );
    }

    #[test]
    fn one_underlying_without_an_answer_leaves_the_others_theirs_and_the_total_none() {
        let state = stressed_state();
        let btc_forward = forward_in("btc", 1);
        let mut eth_forward = forward_in("eth", 1);
        eth_forward.underlying = "ETH/USD".to_owned();
        let mut cross = forward_in("cross", 1);
        cross.underlying = "BTC/EUR".to_owned();
        let result = stress(&state, &[(&btc_forward, 1), (&eth_forward, 1), (&cross, 1)]);
        assert_eq!(btc(&result).loss().unwrap(), Fixed::from_int(41_600));
        assert_eq!(
            result.underlyings["ETH"],
            Err(StressError::NoScenarios("ETH".to_owned()))
        );
        // A quote with no index is grouped under its own name.
        assert_eq!(
            result.underlyings["BTC/EUR"],
            Err(StressError::NoScenarios("BTC/EUR".to_owned()))
        );
        assert!(result.loss().is_err());
    }

    #[test]
    fn a_holding_of_an_unknown_series_fails_the_portfolio() {
        let state = stressed_state();
        let unknown = SeriesId::from("no-such-series".to_owned());
        let result = Stresser::new(&state, &BTreeMap::new(), NOW).portfolio(
            &BTreeMap::new(),
            SETTLEMENT,
            &[(unknown.clone(), 1)],
        );
        assert_eq!(result, Err(StressError::UnknownSeries(unknown)));
    }

    #[test]
    fn a_loss_too_large_for_the_arithmetic_is_an_error() {
        let state = stressed_state();
        let forward = forward_in("forward", 1);
        let result = stress(&state, &[(&forward, i128::MAX / 2)]);
        assert!(matches!(
            result.underlyings["BTC"],
            Err(StressError::ArithmeticError(_))
        ));
    }

    #[test]
    fn scenarios_are_validated() {
        let mut state = with_history(state());
        let add = |state: &mut RiskState, new| state.add_stress_scenario("BTC", new, admin(), NOW);
        assert!(matches!(
            state.add_stress_scenario("ETH", scenario(40, 50), admin(), NOW),
            Err(RiskError::UnknownUnderlying(_))
        ));
        for (price_move, volatility_shock) in [(0, 50), (96, 50), (40, -1), (40, 301)] {
            assert!(matches!(
                add(&mut state, scenario(price_move, volatility_shock)),
                Err(RiskError::OutOfBounds { .. })
            ));
        }
        for label in ["", "  ", &"x".repeat(65)] {
            let mut unlabelled = scenario(40, 50);
            unlabelled.label = label.to_owned();
            assert!(matches!(
                add(&mut state, unlabelled),
                Err(RiskError::InvalidParameter { parameter, .. }) if parameter == "label"
            ));
        }
        let mut tomorrow = scenario(40, 50);
        tomorrow.date = TODAY + 1;
        assert!(matches!(
            add(&mut state, tomorrow),
            Err(RiskError::InvalidParameter { parameter, .. }) if parameter == "date"
        ));
        assert!(state.stress_scenarios("BTC").is_empty());
        assert!(state
            .audit
            .iter()
            .all(|e| !e.description.contains("stress")));
    }

    #[test]
    fn scenarios_are_distinct_and_capped() {
        let mut state = with_history(state());
        let add = |state: &mut RiskState, new| state.add_stress_scenario("BTC", new, admin(), NOW);
        // The bounds are inclusive, and today is history already.
        let mut today = scenario(1, 0);
        today.date = TODAY;
        let first = add(&mut state, today).unwrap();
        let second = add(&mut state, scenario(95, 300)).unwrap();
        assert_ne!(first, second);
        assert!(matches!(
            add(&mut state, scenario(95, 300)),
            Err(RiskError::InvalidParameter { parameter, .. }) if parameter == "scenario"
        ));
        assert!(state
            .audit
            .last()
            .unwrap()
            .description
            .contains("stress scenario"));

        for price_move in 2..i128::try_from(MAX_STRESS_SCENARIOS_PER_UNDERLYING).unwrap() {
            add(&mut state, scenario(price_move, 0)).unwrap();
        }
        assert_eq!(
            state.stress_scenarios("BTC").len(),
            MAX_STRESS_SCENARIOS_PER_UNDERLYING
        );
        assert!(matches!(
            add(&mut state, scenario(50, 0)),
            Err(RiskError::LimitReached(_))
        ));
    }

    #[test]
    fn a_scenario_applies_at_once_and_leaves_through_the_timelock() {
        let mut state = stressed_state();
        let held: StressScenario = state.stress_scenarios("BTC")[0].clone();
        assert!(matches!(
            state.propose_stress_scenario_removal("BTC", held.id + 1, admin(), NOW),
            Err(RiskError::StressEntryNotFound(_))
        ));
        let action_id = state
            .propose_stress_scenario_removal("BTC", held.id, admin(), NOW)
            .unwrap();
        assert_eq!(
            state.pending[&action_id].action,
            TimelockedAction::RemoveStressScenario {
                underlying: "BTC".to_owned(),
                scenario: held.clone(),
            }
        );
        // It still counts while the removal waits.
        assert_eq!(state.stress_scenarios("BTC"), slice::from_ref(&held));
        assert!(matches!(
            state.execute_action(action_id, &not_controller, admin(), AFTER - 1),
            Err(RiskError::TimelockNotExpired { .. })
        ));
        // Proposing again replaces the pending removal instead of adding one.
        let replaced = state
            .propose_stress_scenario_removal("BTC", held.id, admin(), NOW)
            .unwrap();
        assert_eq!(state.pending.len(), 1);
        state
            .execute_action(replaced, &not_controller, admin(), AFTER)
            .unwrap();
        assert!(state.stress_scenarios("BTC").is_empty());

        // A cancelled removal leaves the scenario in place.
        let again = state
            .add_stress_scenario("BTC", scenario(40, 50), admin(), AFTER)
            .unwrap();
        let cancelled = state
            .propose_stress_scenario_removal("BTC", again, admin(), AFTER)
            .unwrap();
        state.cancel_action(cancelled, admin(), AFTER).unwrap();
        assert_eq!(state.stress_scenarios("BTC").len(), 1);
    }

    #[test]
    fn two_removals_of_one_entry_cannot_both_run() {
        let mut state = stressed_state();
        let held = state.stress_scenarios("BTC")[0].clone();
        let action_id = state
            .propose_stress_scenario_removal("BTC", held.id, admin(), NOW)
            .unwrap();
        // The entry leaves by another way before the action runs.
        state.apply_stress_scenario_removal("BTC", &held).unwrap();
        assert!(matches!(
            state.execute_action(action_id, &not_controller, admin(), AFTER),
            Err(RiskError::ActionNoLongerValid(_))
        ));
        assert!(state.pending.contains_key(&action_id));
    }

    #[test]
    fn stressed_periods_are_validated_never_overlap_and_leave_through_the_timelock() {
        let mut library = with_history(state());
        let add =
            |library: &mut RiskState, new| library.add_stressed_period("BTC", new, admin(), NOW);
        let invalid = |result: Result<u64, RiskError>, expected: &str| {
            assert!(
                matches!(&result, Err(RiskError::InvalidParameter { parameter, .. }) if parameter == expected),
                "{result:?}"
            );
        };
        invalid(add(&mut library, period(18_340, 18_333)), "period");
        invalid(
            add(
                &mut library,
                period(18_000, 18_000 + MAX_STRESSED_PERIOD_DAYS),
            ),
            "period",
        );
        invalid(add(&mut library, period(TODAY, TODAY + 1)), "to_date");
        let mut unlabelled = period(18_322, 18_352);
        unlabelled.label = String::new();
        invalid(add(&mut library, unlabelled), "label");
        assert!(library.stressed_periods("BTC").is_empty());

        // March 2020, then May 2022 added first: they are kept oldest first.
        let may_2022 = add(&mut library, period(19_113, 19_143)).unwrap();
        let march_2020 = add(&mut library, period(18_322, 18_352)).unwrap();
        let ids: Vec<u64> = library
            .stressed_periods("BTC")
            .iter()
            .map(|p| p.id)
            .collect();
        assert_eq!(ids, [march_2020, may_2022]);
        // The longest period allowed, and one day shared with another.
        add(
            &mut library,
            period(17_000, 17_000 + MAX_STRESSED_PERIOD_DAYS - 1),
        )
        .unwrap();
        invalid(add(&mut library, period(18_352, 18_360)), "period");
        invalid(add(&mut library, period(18_300, 18_322)), "period");
        invalid(add(&mut library, period(18_330, 18_335)), "period");
        add(&mut library, period(18_353, 18_360)).unwrap();

        let held: StressedPeriod = library.stressed_periods("BTC")[1].clone();
        assert_eq!(held.id, march_2020);
        assert!(matches!(
            library.propose_stressed_period_removal("BTC", 999, admin(), NOW),
            Err(RiskError::StressEntryNotFound(999))
        ));
        let action_id = library
            .propose_stressed_period_removal("BTC", march_2020, admin(), NOW)
            .unwrap();
        assert_eq!(library.stressed_periods("BTC").len(), 4);
        library
            .execute_action(action_id, &not_controller, admin(), AFTER)
            .unwrap();
        assert!(library
            .stressed_periods("BTC")
            .iter()
            .all(|p| p.id != march_2020));
        // Its days are free again.
        add(&mut library, period(18_330, 18_335)).unwrap();

        let mut full = with_history(state());
        for i in 0..u32::try_from(MAX_STRESSED_PERIODS_PER_UNDERLYING).unwrap() {
            add(&mut full, period(10_000 + 10 * i, 10_005 + 10 * i)).unwrap();
        }
        assert!(matches!(
            add(&mut full, period(15_000, 15_005)),
            Err(RiskError::LimitReached(_))
        ));
    }

    #[test]
    fn a_period_reports_the_history_it_holds() {
        let mut state = with_history(state());
        // The history of the fixture covers the 300 days before today.
        let covered = state
            .add_stressed_period("BTC", period(TODAY - 10, TODAY - 6), admin(), NOW)
            .unwrap();
        let before = state
            .add_stressed_period("BTC", period(18_322, 18_352), admin(), NOW)
            .unwrap();
        let points = |id: u64| {
            let period = state
                .stressed_periods("BTC")
                .iter()
                .find(|p| p.id == id)
                .unwrap();
            state.stressed_period_points("BTC", period)
        };
        assert_eq!(points(covered), 5);
        assert_eq!(points(before), 0);
    }

    #[test]
    fn a_phase_three_state_decodes_without_the_stress_library() {
        /// `RiskState` as phase 3 persisted it, before `stress`.
        #[derive(CandidType)]
        struct PhaseThreeRiskState {
            risk_admins: BTreeSet<Principal>,
            global: GlobalRiskParams,
            underlyings: BTreeMap<String, UnderlyingRiskParams>,
            calendars: BTreeMap<String, Vec<CalendarEvent>>,
            histories: BTreeMap<String, PriceHistory>,
            uploads: BTreeMap<u64, HistoryUpload>,
            pending: BTreeMap<u64, PendingAction>,
            audit: Vec<RiskAuditEntry>,
            next_event_id: u64,
            next_upload_id: u64,
            next_action_id: u64,
            prices: Option<PriceState>,
            marks: Option<MarkState>,
        }
        let current = state();
        assert_eq!(current.stress, None);
        let blob = encode_one(PhaseThreeRiskState {
            risk_admins: current.risk_admins.clone(),
            global: current.global.clone(),
            underlyings: current.underlyings.clone(),
            calendars: current.calendars.clone(),
            histories: current.histories.clone(),
            uploads: current.uploads.clone(),
            pending: current.pending.clone(),
            audit: current.audit.clone(),
            next_event_id: current.next_event_id,
            next_upload_id: current.next_upload_id,
            next_action_id: current.next_action_id,
            prices: current.prices.clone(),
            marks: current.marks.clone(),
        })
        .unwrap();
        let decoded: RiskState = decode_one(&blob).unwrap();
        assert_eq!(decoded, current);
        assert!(decoded.stress_scenarios("BTC").is_empty());
        assert!(decoded.stressed_periods("BTC").is_empty());

        // And with a library and a pending removal, the state survives its own encoding.
        let mut with_library = stressed_state();
        with_library
            .add_stressed_period("BTC", period(18_322, 18_352), admin(), NOW)
            .unwrap();
        let id = with_library.stress_scenarios("BTC")[0].id;
        with_library
            .propose_stress_scenario_removal("BTC", id, admin(), NOW)
            .unwrap();
        let round_trip: RiskState = decode_one(&encode_one(&with_library).unwrap()).unwrap();
        assert_eq!(round_trip, with_library);
    }
}
