//! Marks: the price of a series for margin, profit and loss, and liquidation
//! (`docs/risk/margin-model.md`, section 5.2; phase 3 plan, sections 3 to 8).
//!
//! A mark is computed when asked, from the index, the money-market rates, the volatility estimate,
//! the calendar, the book and the clock. Nothing stores it. The one stored figure is the average
//! of the basis each `Linear` series was observed at, which has memory by definition. Nothing
//! consumes a mark yet: liquidation on it is phase 5 of the design, margin on it phase 6.

use core::cmp::Reverse;
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
};

use candid::{CandidType, Principal};
use serde::{Deserialize, Serialize};
use shared::types::{PayoffType, Series, SeriesId};

use crate::{
    api::risk::errors::{MarkError, RiskError},
    risk::{
        black76::{Black76, Black76Error, OptionKind},
        fixed::{Fixed, FixedError},
        index::{index_underlying_of, IndexStatus},
        params::{
            canonical_currency, check_basis_time_constant, check_money_market_rate,
            DEFAULT_BASIS_TIME_CONSTANT_NS, DEFAULT_IMPACT_NOTIONAL, DEFAULT_IV_BAND,
            DEFAULT_MARK_BAND, IMPACT_NOTIONAL_BOUNDS, IV_BAND_BOUNDS, MARK_BAND_BOUNDS, USD,
            YEAR_NS,
        },
        state::{RiskChangeOutcome, RiskState},
        timelock::{ActionKey, TimelockedAction},
        volatility::volatility_time_until,
    },
    types::trade::{LimitOrder, OrderId, Side},
};

/// How the book of an underlying's series may move their marks.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct MarkParams {
    /// How far from the model forward the book may take the mark of a `Linear` series.
    pub mark_band: Fixed,
    /// How far from the model volatility an implied volatility may lie and still be used.
    pub iv_band: Fixed,
    /// Size, in USD at the model forward, a side of the book must hold for its quote to count.
    pub impact_notional: Fixed,
    /// Time constant of the average of the observed basis.
    pub basis_time_constant_ns: u64,
}

impl Default for MarkParams {
    fn default() -> Self {
        Self {
            mark_band: DEFAULT_MARK_BAND,
            iv_band: DEFAULT_IV_BAND,
            impact_notional: DEFAULT_IMPACT_NOTIONAL,
            basis_time_constant_ns: DEFAULT_BASIS_TIME_CONSTANT_NS,
        }
    }
}

impl MarkParams {
    pub fn validate(&self) -> Result<(), RiskError> {
        MARK_BAND_BOUNDS.check("mark_band", self.mark_band)?;
        IV_BAND_BOUNDS.check("iv_band", self.iv_band)?;
        IMPACT_NOTIONAL_BOUNDS.check("impact_notional_usd", self.impact_notional)?;
        check_basis_time_constant(self.basis_time_constant_ns)
    }

    /// Whether `self` only tightens `current`: no band wider, no less size asked of the book, an
    /// average no faster. Only such a change applies without the timelock.
    #[must_use]
    pub fn tightens(&self, current: &Self) -> bool {
        self.mark_band <= current.mark_band
            && self.iv_band <= current.iv_band
            && self.impact_notional >= current.impact_notional
            && self.basis_time_constant_ns >= current.basis_time_constant_ns
    }
}

/// The exponential average of the basis a `Linear` series was observed at.
#[derive(CandidType, Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct BasisAverage {
    /// The average, as a fraction of the model forward.
    pub value: Fixed,
    /// When it last moved.
    pub updated_at_ns: u64,
}

impl BasisAverage {
    /// Moves the average towards `observed` (zero when the series is not liquid) by
    /// `1 - exp(-elapsed / time_constant)`, and keeps it within `band`.
    pub fn advance(
        &mut self,
        observed: Option<Fixed>,
        band: Fixed,
        time_constant_ns: u64,
        now_ns: u64,
    ) -> Result<(), FixedError> {
        let elapsed = now_ns.saturating_sub(self.updated_at_ns);
        let kept = Fixed::ZERO
            .checked_sub(Fixed::from_ratio(
                i128::from(elapsed),
                i128::from(time_constant_ns),
            )?)?
            .exp()?;
        let target = observed.unwrap_or(Fixed::ZERO);
        let moved = target.checked_add(self.value.checked_sub(target)?.checked_mul(kept)?)?;
        self.value = within_band(moved, band)?;
        self.updated_at_ns = now_ns;
        Ok(())
    }
}

/// Everything marks persist. Stored as the optional `marks` field of `RiskState`, so a phase-2
/// blob decodes without it.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct MarkState {
    /// Annual simple money-market rate of each currency.
    pub rates: BTreeMap<String, Fixed>,
    /// Mark parameters of each underlying that has its own; the others use the defaults.
    pub params: BTreeMap<String, MarkParams>,
    /// The basis average of each `Linear` series with a mark that has not expired.
    pub basis: BTreeMap<SeriesId, BasisAverage>,
}

/// Where a mark comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MarkSource {
    /// The carry-adjusted forward, or Black-76 on it with the model volatility.
    Model,
    /// The mid of the book of a liquid `Linear` series, within `mark_band` of the model.
    Book,
    /// Black-76 with the volatility implied by both quotes of the book, within `iv_band` of the
    /// model's.
    BookImplied,
}

/// What a mark carries beyond its price, by payoff.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MarkDetail {
    Linear {
        /// `forward x (1 + basis_average)`.
        liquidation_mark: Fixed,
        basis_average: Fixed,
    },
    Option {
        /// The volatility the price uses, daily, per unit of volatility time.
        volatility: Fixed,
        /// Volatility time to expiry, in days.
        volatility_time: Fixed,
        /// The value today of one USD paid at expiry.
        discount: Fixed,
    },
}

/// The mark of one series.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mark {
    /// The index value the mark is built on.
    pub index: Fixed,
    /// The index is stale: the mark stands on its last value.
    pub index_stale: bool,
    /// The carry-adjusted model forward.
    pub forward: Fixed,
    pub mark: Fixed,
    pub source: MarkSource,
    pub quotes: ImpactQuotes,
    pub detail: MarkDetail,
}

/// The impact price of each side of a book, where the side holds enough size.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ImpactQuotes {
    pub bid: Option<Fixed>,
    pub ask: Option<Fixed>,
}

/// The resting orders of one series: bids from the highest price down, asks from the lowest up.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Book {
    bids: Vec<(Fixed, i128)>,
    asks: Vec<(Fixed, i128)>,
}

impl Book {
    /// The book of every series with resting orders, from one pass over `orders`. Orders on an
    /// outcome, with no size or with a price that is not positive are left out.
    #[must_use]
    pub fn by_series(orders: &BTreeMap<OrderId, LimitOrder>) -> BTreeMap<SeriesId, Self> {
        let mut books: BTreeMap<SeriesId, Self> = BTreeMap::new();
        for order in orders.values() {
            if order.outcome_id.is_some() || order.qty <= 0 {
                continue;
            }
            let Ok(price) = Fixed::from_decimal(&order.price.decimal) else {
                continue;
            };
            if price <= Fixed::ZERO {
                continue;
            }
            let book = books.entry(order.series_id.clone()).or_default();
            match order.side {
                Side::Buy => book.bids.push((price, order.qty)),
                Side::Sell => book.asks.push((price, order.qty)),
            }
        }
        for book in books.values_mut() {
            book.bids.sort_by_key(|(price, _)| Reverse(*price));
            book.asks.sort_by_key(|(price, _)| *price);
        }
        books
    }

    /// The impact price of each side: the price of the order at which the size from the best
    /// price on, valued at `forward`, reaches `impact_notional`. A side that holds less has none,
    /// so one small order cannot set a mark.
    pub fn impact(
        &self,
        forward: Fixed,
        impact_notional: Fixed,
    ) -> Result<ImpactQuotes, FixedError> {
        Ok(ImpactQuotes {
            bid: impact_price(&self.bids, forward, impact_notional)?,
            ask: impact_price(&self.asks, forward, impact_notional)?,
        })
    }
}

fn impact_price(
    side: &[(Fixed, i128)],
    forward: Fixed,
    impact_notional: Fixed,
) -> Result<Option<Fixed>, FixedError> {
    let mut size: i128 = 0;
    for (price, qty) in side {
        size = size.checked_add(*qty).ok_or(FixedError::Overflow)?;
        let notional = forward
            .raw()
            .checked_mul(size)
            .ok_or(FixedError::Overflow)?;
        if notional >= impact_notional.raw() {
            return Ok(Some(*price));
        }
    }
    Ok(None)
}

/// `value` brought within `band` of zero.
fn within_band(value: Fixed, band: Fixed) -> Result<Fixed, FixedError> {
    Ok(value.min(band).max(Fixed::ZERO.checked_sub(band)?))
}

/// Years of 365 days from `now_ns` to `expiry_ns`; zero at and after expiry.
pub fn years_to(now_ns: u64, expiry_ns: u64) -> Result<Fixed, FixedError> {
    Fixed::from_ratio(
        i128::from(expiry_ns.saturating_sub(now_ns)),
        i128::from(YEAR_NS),
    )
}

/// The carry-adjusted forward `spot x (1 + (quote_rate - base_rate) x years)`, simple interest.
pub fn forward(
    spot: Fixed,
    quote_rate: Fixed,
    base_rate: Fixed,
    years: Fixed,
) -> Result<Fixed, FixedError> {
    let carry = quote_rate.checked_sub(base_rate)?.checked_mul(years)?;
    spot.checked_mul(Fixed::ONE.checked_add(carry)?)
}

/// The value today of one unit paid in `years`, at simple interest: `1 / (1 + rate x years)`.
pub fn discount(rate: Fixed, years: Fixed) -> Result<Fixed, FixedError> {
    Fixed::ONE.checked_div(Fixed::ONE.checked_add(rate.checked_mul(years)?)?)
}

/// The basis `mid / forward - 1` of a liquid book, within `mark_band`. `None` when the book is
/// not liquid: a side has no impact price, or the two are further apart than twice the band
/// (phase 3 plan, decision 7).
pub fn observed_basis(
    quotes: ImpactQuotes,
    forward: Fixed,
    mark_band: Fixed,
) -> Result<Option<Fixed>, FixedError> {
    let (Some(bid), Some(ask)) = (quotes.bid, quotes.ask) else {
        return Ok(None);
    };
    let spread = ask.checked_sub(bid)?.checked_abs()?;
    let widest = forward
        .checked_mul(mark_band)?
        .checked_mul(Fixed::from_int(2))?;
    if spread > widest {
        return Ok(None);
    }
    let mid = bid.checked_add(ask)?.checked_div_int(2)?;
    let basis = mid.checked_div(forward)?.checked_sub(Fixed::ONE)?;
    within_band(basis, mark_band).map(Some)
}

/// What an option mark is computed from.
#[derive(Clone, Copy, Debug)]
pub struct OptionInputs {
    pub option: Black76,
    /// The model's total standard deviation to expiry.
    pub model_stdev: Fixed,
    pub iv_band: Fixed,
}

/// The price of an option, the total standard deviation it uses and where that comes from: the
/// average of the two implied by the book when both quotes have one within `iv_band` of the
/// model's, the model's otherwise (phase 3 plan, decision 10).
pub fn option_mark(
    inputs: &OptionInputs,
    quotes: ImpactQuotes,
) -> Result<(Fixed, Fixed, MarkSource), Black76Error> {
    let implied = |quote: Option<Fixed>| implied_within_band(inputs, quote);
    let (stdev, source) = match (implied(quotes.bid)?, implied(quotes.ask)?) {
        (Some(bid), Some(ask)) => (
            bid.checked_add(ask)?.checked_div_int(2)?,
            MarkSource::BookImplied,
        ),
        _ => (inputs.model_stdev, MarkSource::Model),
    };
    Ok((inputs.option.price(stdev)?, stdev, source))
}

/// The total standard deviation a quote implies, when it has one and it lies within the band.
fn implied_within_band(
    inputs: &OptionInputs,
    quote: Option<Fixed>,
) -> Result<Option<Fixed>, Black76Error> {
    let Some(price) = quote else {
        return Ok(None);
    };
    let implied = match inputs.option.implied_stdev(price) {
        Ok(implied) => implied,
        Err(
            Black76Error::PriceBelowIntrinsic
            | Black76Error::PriceAboveBound
            | Black76Error::NotConverged,
        ) => return Ok(None),
        Err(error) => return Err(error),
    };
    let distance = implied.checked_sub(inputs.model_stdev)?.checked_abs()?;
    let allowed = inputs.model_stdev.checked_mul(inputs.iv_band)?;
    Ok((distance <= allowed).then_some(implied))
}

fn arithmetic(error: FixedError) -> MarkError {
    MarkError::ArithmeticError(error.to_string())
}

fn pricing(error: Black76Error) -> MarkError {
    MarkError::ArithmeticError(format!("{error:?}"))
}

/// What every mark of a series starts from.
struct Priced {
    /// The underlying whose index prices the series.
    underlying: String,
    index: Fixed,
    index_stale: bool,
    years: Fixed,
    usd_rate: Fixed,
    forward: Fixed,
    params: MarkParams,
}

fn no_longer_valid(reason: impl Into<String>) -> RiskError {
    RiskError::ActionNoLongerValid(reason.into())
}

impl RiskState {
    /// The mark state, empty when none was ever stored.
    #[must_use]
    pub fn mark_state(&self) -> Cow<'_, MarkState> {
        self.marks
            .as_ref()
            .map_or_else(|| Cow::Owned(MarkState::default()), Cow::Borrowed)
    }

    fn mark_state_mut(&mut self) -> &mut MarkState {
        self.marks.get_or_insert_with(MarkState::default)
    }

    /// The mark parameters in force for an underlying: its own, or the defaults.
    #[must_use]
    pub fn mark_params(&self, underlying: &str) -> MarkParams {
        self.mark_state()
            .params
            .get(underlying)
            .cloned()
            .unwrap_or_default()
    }

    /// Sets the money-market rate of a currency. The first rate applies at once; a rate has no
    /// safe direction, so every later change waits behind the timelock.
    pub fn set_money_market_rate(
        &mut self,
        raw_currency: &str,
        rate: Fixed,
        caller: Principal,
        now_ns: u64,
    ) -> Result<RiskChangeOutcome, RiskError> {
        let currency = canonical_currency(raw_currency)?;
        check_money_market_rate(rate)?;
        match self.mark_state().rates.get(&currency).copied() {
            None => {
                self.audit(caller, now_ns, format!("set the {currency} rate to {rate}"));
                self.mark_state_mut().rates.insert(currency, rate);
                Ok(RiskChangeOutcome::Applied)
            }
            Some(current) if current == rate => Ok(RiskChangeOutcome::Applied),
            Some(current) => {
                let pending = self.propose(
                    TimelockedAction::ChangeMoneyMarketRate {
                        currency,
                        from: current,
                        to: rate,
                    },
                    caller,
                    now_ns,
                )?;
                Ok(Self::pending_outcome(&pending))
            }
        }
    }

    /// Executes a pending change of a money-market rate.
    pub(super) fn apply_rate_change(
        &mut self,
        currency: &str,
        from: Fixed,
        to: Fixed,
    ) -> Result<(), RiskError> {
        check_money_market_rate(to)?;
        let rate = self
            .mark_state_mut()
            .rates
            .get_mut(currency)
            .ok_or_else(|| no_longer_valid(format!("{currency} has no rate")))?;
        if *rate != from {
            return Err(no_longer_valid(format!(
                "the {currency} rate is {rate} now, not {from}"
            )));
        }
        *rate = to;
        Ok(())
    }

    /// Sets the mark parameters of an underlying. A change that only tightens the ones in force
    /// (the defaults, until an underlying has its own) applies at once; any loosening waits
    /// behind the timelock.
    pub fn set_mark_params(
        &mut self,
        raw_underlying: &str,
        params: MarkParams,
        caller: Principal,
        now_ns: u64,
    ) -> Result<RiskChangeOutcome, RiskError> {
        let underlying = self.known_underlying(raw_underlying)?;
        params.validate()?;
        let current = self.mark_params(&underlying);
        if params == current {
            return Ok(RiskChangeOutcome::Applied);
        }
        if params.tightens(&current) {
            self.audit(
                caller,
                now_ns,
                format!("tightened {underlying} mark parameters from {current:?} to {params:?}"),
            );
            self.withdraw_pending(
                &ActionKey::MarkParams(underlying.clone()),
                "superseded by a tightening",
                caller,
                now_ns,
            );
            self.mark_state_mut().params.insert(underlying, params);
            return Ok(RiskChangeOutcome::Applied);
        }
        let pending = self.propose(
            TimelockedAction::ChangeMarkParams {
                underlying,
                from: current,
                to: params,
            },
            caller,
            now_ns,
        )?;
        Ok(Self::pending_outcome(&pending))
    }

    /// Executes a pending change of mark parameters.
    pub(super) fn apply_mark_params_change(
        &mut self,
        underlying: &str,
        from: &MarkParams,
        to: &MarkParams,
    ) -> Result<(), RiskError> {
        to.validate()?;
        if &self.mark_params(underlying) != from {
            return Err(no_longer_valid(format!(
                "the {underlying} mark parameters changed after the proposal"
            )));
        }
        self.mark_state_mut()
            .params
            .insert(underlying.to_owned(), to.clone());
        Ok(())
    }

    fn rate(&self, currency: &str) -> Result<Fixed, MarkError> {
        self.mark_state()
            .rates
            .get(currency)
            .copied()
            .ok_or_else(|| MarkError::RateNotSet(currency.to_owned()))
    }

    /// The index, the rates and the forward of a series at `now_ns`.
    fn priced(&self, series: &Series, now_ns: u64) -> Result<Priced, MarkError> {
        let no_index = || MarkError::NoIndex(series.underlying.clone());
        let underlying = index_underlying_of(&series.underlying).ok_or_else(no_index)?;
        let prices = self.price_state();
        let index = prices.indices.get(&underlying).ok_or_else(no_index)?;
        let value = index
            .value
            .ok_or_else(|| MarkError::IndexNotEstablished(underlying.clone()))?;
        let usd_rate = self.rate(USD)?;
        let base_rate = self.rate(&underlying)?;
        let years = years_to(now_ns, series.expiry_ns).map_err(arithmetic)?;
        let forward = forward(value.price, usd_rate, base_rate, years).map_err(arithmetic)?;
        if forward <= Fixed::ZERO {
            return Err(MarkError::ArithmeticError(format!(
                "the forward {forward} is not positive"
            )));
        }
        Ok(Priced {
            index: value.price,
            index_stale: index.status(now_ns) == IndexStatus::Stale,
            years,
            usd_rate,
            forward,
            params: self.mark_params(&underlying),
            underlying,
        })
    }

    /// Moves the basis average of every `Linear` series that has a forward and has not expired,
    /// towards the basis its book shows now, and drops the averages of every other series. Run
    /// once per index round.
    pub fn update_basis_averages<'a>(
        &mut self,
        series: impl Iterator<Item = &'a Series>,
        orders: &BTreeMap<OrderId, LimitOrder>,
        now_ns: u64,
    ) {
        let books = Book::by_series(orders);
        let mut live = BTreeSet::new();
        for series in series {
            if series.payoff_type != PayoffType::Linear || now_ns >= series.expiry_ns {
                continue;
            }
            let Ok(priced) = self.priced(series, now_ns) else {
                continue;
            };
            live.insert(series.series_id.clone());
            let params = &priced.params;
            let observed = books
                .get(&series.series_id)
                .map_or(Ok(ImpactQuotes::default()), |book| {
                    book.impact(priced.forward, params.impact_notional)
                })
                .and_then(|quotes| observed_basis(quotes, priced.forward, params.mark_band));
            let Ok(observed) = observed else {
                continue;
            };
            let average = self
                .mark_state_mut()
                .basis
                .entry(series.series_id.clone())
                .or_insert(BasisAverage {
                    value: Fixed::ZERO,
                    updated_at_ns: now_ns,
                });
            let mut advanced = *average;
            if advanced
                .advance(
                    observed,
                    params.mark_band,
                    params.basis_time_constant_ns,
                    now_ns,
                )
                .is_ok()
            {
                *average = advanced;
            }
        }
        if let Some(marks) = self.marks.as_mut() {
            marks.basis.retain(|series_id, _| live.contains(series_id));
        }
    }
}

/// Computes marks at one time, from one state and the resting orders, read once. The floored
/// volatility of an underlying is estimated once, whatever the number of its options asked for.
pub struct Marker<'a> {
    state: &'a RiskState,
    books: BTreeMap<SeriesId, Book>,
    now_ns: u64,
    volatilities: BTreeMap<String, Result<Fixed, MarkError>>,
}

impl<'a> Marker<'a> {
    #[must_use]
    pub fn new(state: &'a RiskState, orders: &BTreeMap<OrderId, LimitOrder>, now_ns: u64) -> Self {
        Self {
            state,
            books: Book::by_series(orders),
            now_ns,
            volatilities: BTreeMap::new(),
        }
    }

    /// The mark of `series`, or why it has none.
    pub fn mark(&mut self, series: &Series) -> Result<Mark, MarkError> {
        let kind = match series.payoff_type {
            PayoffType::Linear => None,
            PayoffType::Call => Some(OptionKind::Call),
            PayoffType::Put => Some(OptionKind::Put),
            PayoffType::Binary | PayoffType::Categorical => return Err(MarkError::NoMarkForPayoff),
        };
        let priced = self.state.priced(series, self.now_ns)?;
        let quotes = self
            .books
            .get(&series.series_id)
            .map_or(Ok(ImpactQuotes::default()), |book| {
                book.impact(priced.forward, priced.params.impact_notional)
            })
            .map_err(arithmetic)?;
        let (mark, source, detail) = match kind {
            None => self.linear(series, &priced, quotes).map_err(arithmetic)?,
            Some(kind) => self.option(series, kind, &priced, quotes)?,
        };
        Ok(Mark {
            index: priced.index,
            index_stale: priced.index_stale,
            forward: priced.forward,
            mark,
            source,
            quotes,
            detail,
        })
    }

    fn linear(
        &self,
        series: &Series,
        priced: &Priced,
        quotes: ImpactQuotes,
    ) -> Result<(Fixed, MarkSource, MarkDetail), FixedError> {
        let band = priced.params.mark_band;
        let at_basis = |basis: Fixed| priced.forward.checked_mul(Fixed::ONE.checked_add(basis)?);
        let (mark, source) = match observed_basis(quotes, priced.forward, band)? {
            Some(basis) => (at_basis(basis)?, MarkSource::Book),
            None => (priced.forward, MarkSource::Model),
        };
        let stored = self
            .state
            .mark_state()
            .basis
            .get(&series.series_id)
            .map_or(Fixed::ZERO, |average| average.value);
        // The band may have been narrowed since the average last moved.
        let basis_average = within_band(stored, band)?;
        Ok((
            mark,
            source,
            MarkDetail::Linear {
                liquidation_mark: at_basis(basis_average)?,
                basis_average,
            },
        ))
    }

    fn option(
        &mut self,
        series: &Series,
        kind: OptionKind,
        priced: &Priced,
        quotes: ImpactQuotes,
    ) -> Result<(Fixed, MarkSource, MarkDetail), MarkError> {
        let strike = series.strike.as_ref().ok_or(MarkError::MissingStrike)?;
        let strike = Fixed::from_decimal(&strike.decimal).map_err(arithmetic)?;
        let sigma = self.volatility(&priced.underlying)?;
        let volatility_time = self.volatility_time(&priced.underlying, series.expiry_ns)?;
        let discount = discount(priced.usd_rate, priced.years).map_err(arithmetic)?;
        let root_time = volatility_time.sqrt().map_err(arithmetic)?;
        let inputs = OptionInputs {
            option: Black76::new(kind, priced.forward, strike, discount).map_err(pricing)?,
            model_stdev: sigma.checked_mul(root_time).map_err(arithmetic)?,
            iv_band: priced.params.iv_band,
        };
        let (mark, stdev, source) = option_mark(&inputs, quotes).map_err(pricing)?;
        // At expiry no time is left to spread a standard deviation over: the model's stands.
        let volatility = if source == MarkSource::BookImplied && root_time > Fixed::ZERO {
            stdev.checked_div(root_time).map_err(arithmetic)?
        } else {
            sigma
        };
        Ok((
            mark,
            source,
            MarkDetail::Option {
                volatility,
                volatility_time,
                discount,
            },
        ))
    }

    /// The floored daily volatility of an underlying, estimated once per `Marker`.
    fn volatility(&mut self, underlying: &str) -> Result<Fixed, MarkError> {
        if let Some(known) = self.volatilities.get(underlying) {
            return known.clone();
        }
        let unavailable = || MarkError::VolatilityUnavailable(underlying.to_owned());
        let volatility = match self.state.volatility(underlying, self.now_ns) {
            Ok(reading) => reading.estimate.sigma_used.ok_or_else(unavailable),
            Err(RiskError::ArithmeticError(reason)) => Err(MarkError::ArithmeticError(reason)),
            Err(_) => Err(unavailable()),
        };
        self.volatilities
            .insert(underlying.to_owned(), volatility.clone());
        volatility
    }

    fn volatility_time(&self, underlying: &str, expiry_ns: u64) -> Result<Fixed, MarkError> {
        let unavailable = || MarkError::VolatilityUnavailable(underlying.to_owned());
        let weekend_weight = self
            .state
            .underlyings
            .get(underlying)
            .ok_or_else(unavailable)?
            .weekend_weight;
        let events = self
            .state
            .calendars
            .get(underlying)
            .map_or(&[][..], Vec::as_slice);
        volatility_time_until(self.now_ns, expiry_ns, weekend_weight, events).map_err(arithmetic)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use candid::{decode_one, encode_one, CandidType, Principal};
    use shared::types::{
        BalanceDomain, Description, PayoffType, PayoutUnit, Price, Resolution, Series, SeriesId,
    };

    use super::{
        discount, forward, observed_basis, option_mark, years_to, BasisAverage, Book, ImpactQuotes,
        Mark, MarkDetail, MarkParams, MarkSource, Marker, OptionInputs,
    };
    use crate::{
        api::risk::errors::{MarkError, RiskError},
        risk::{
            black76::{Black76, OptionKind},
            calendar::{CalendarEvent, NS_PER_DAY},
            fixed::{Fixed, SCALE},
            history::{HistoryUpload, PriceHistory, PricePoint},
            index::{IndexParams, IndexValue, PriceState},
            params::{
                GlobalRiskParams, UnderlyingRiskParams, DEFAULT_TIMELOCK_DURATION_NS, YEAR_NS,
            },
            state::{RiskAuditEntry, RiskChangeOutcome, RiskState, UnderlyingParamsInput},
            timelock::{PendingAction, TimelockedAction},
        },
        types::trade::{LimitOrder, OrderId, Side},
    };

    const HOUR: u64 = 3_600 * 1_000_000_000;
    /// Monday 2026-11-09 at noon.
    pub(crate) const NOW: u64 = 20_766 * NS_PER_DAY + 12 * HOUR;
    const AFTER: u64 = NOW + DEFAULT_TIMELOCK_DURATION_NS;
    const SPOT: i64 = 100_000;

    pub(crate) fn admin() -> Principal {
        Principal::from_slice(&[1])
    }

    pub(crate) fn not_controller(_: &Principal) -> bool {
        false
    }

    fn fraction(raw: i128) -> Fixed {
        Fixed::from_raw(raw)
    }

    pub(crate) fn percent(n: i128) -> Fixed {
        Fixed::from_raw(n * SCALE / 100)
    }

    /// BTC configured, with an index that has never had a value.
    fn configured() -> RiskState {
        let mut state = RiskState::default();
        state
            .set_underlying_params(
                "BTC",
                UnderlyingParamsInput {
                    lambda: percent(94),
                    weekend_weight: Fixed::ONE,
                    floor_ratio: percent(75),
                    mpor_days: 5,
                    oracle_asset_id: None,
                },
                admin(),
                NOW,
            )
            .unwrap();
        state
            .set_index_params(
                "BTC",
                IndexParams {
                    xrc_symbol: "BTC".to_owned(),
                    min_sources: 3,
                    jump_limit: percent(10),
                    stale_after_ns: HOUR / 4,
                },
                admin(),
                NOW,
            )
            .unwrap();
        state
    }

    /// BTC at 100,000 now, USD at 4% and BTC at 0%: a one-year forward is 104,000.
    pub(crate) fn state() -> RiskState {
        let mut state = configured();
        let value = IndexValue {
            price: Fixed::from_int(SPOT),
            observed_at_ns: NOW,
            sources: 5,
        };
        state
            .record_index_rate("BTC", 0, Ok(value), admin(), NOW)
            .unwrap();
        state
            .set_money_market_rate("usd", percent(4), admin(), NOW)
            .unwrap();
        state
            .set_money_market_rate("BTC", Fixed::ZERO, admin(), NOW)
            .unwrap();
        state
    }

    /// 300 days of alternating +1% and -1% moves ending yesterday: a daily volatility of about
    /// 1%, and enough returns for the floor.
    pub(crate) fn with_history(mut state: RiskState) -> RiskState {
        let mut price = Fixed::from_int(100);
        let points: Vec<PricePoint> = (0..300_u32)
            .map(|i| {
                let factor = if i % 2 == 0 { 101 } else { 99 };
                price = price.checked_mul(percent(factor)).unwrap();
                PricePoint {
                    date: 20_766 - 300 + i,
                    price,
                }
            })
            .collect();
        let mut history = PriceHistory::default();
        history.merge(&points);
        state.histories.insert("BTC".to_owned(), history);
        state
    }

    pub(crate) fn series(
        id: &str,
        payoff_type: PayoffType,
        strike: Option<u128>,
        expiry_ns: u64,
    ) -> Series {
        Series {
            resolution: Resolution::new("Resolved per oracle at expiry"),
            series_id: SeriesId::from(id.to_owned()),
            underlying: "BTC/USD".to_owned(),
            expiry_ns,
            start_ns: None,
            payoff_type,
            strike: strike.map(|dollars| Price::new(dollars, 0)),
            settlement_cap: None,
            price_precision: 6,
            payout_unit: PayoutUnit::usd(),
            oracle_source: "oracle".to_owned(),
            creator: Principal::anonymous(),
            created_at_ns: 0,
            title: "Test".to_owned(),
            description: Description::plain("Test"),
            outcomes: None,
            icon_url: None,
            banner_url: None,
            balance_domain: BalanceDomain::Settlement,
            trading_access: vec![],
            engine_id: None,
            forked_from: None,
            trading_rules: None,
            locale: None,
        }
    }

    fn one_year_forward() -> Series {
        series("forward", PayoffType::Linear, None, NOW + YEAR_NS)
    }

    type Orders = BTreeMap<OrderId, LimitOrder>;

    /// Resting orders on `series_id`: `(side, quantity, price in dollars)`.
    fn orders(series_id: &str, resting: &[(Side, i128, u128)]) -> Orders {
        resting
            .iter()
            .enumerate()
            .map(|(i, (side, qty, dollars))| {
                let order_id = OrderId::from(format!("{series_id}-{i}"));
                let order = LimitOrder {
                    order_id: order_id.clone(),
                    creator: Principal::anonymous().into(),
                    series_id: SeriesId::from(series_id.to_owned()),
                    outcome_id: None,
                    side: *side,
                    qty: *qty,
                    price: Price::new(*dollars, 0),
                    blocked_margin_usd: 0,
                    balance_domain: BalanceDomain::Settlement,
                    vetted_by_rules: None,
                };
                (order_id, order)
            })
            .collect()
    }

    fn mark_of(state: &RiskState, series: &Series, orders: &Orders) -> Result<Mark, MarkError> {
        Marker::new(state, orders, NOW).mark(series)
    }

    fn linear_detail(mark: &Mark) -> (Fixed, Fixed) {
        let MarkDetail::Linear {
            liquidation_mark,
            basis_average,
        } = mark.detail
        else {
            panic!("not a Linear mark");
        };
        (liquidation_mark, basis_average)
    }

    #[test]
    fn the_forward_carries_the_difference_of_the_rates() {
        let spot = Fixed::from_int(100);
        let half_year = years_to(0, YEAR_NS / 2).unwrap();
        assert_eq!(half_year, percent(50));
        // 4% against 0% over half a year: +2%.
        assert_eq!(
            forward(spot, percent(4), Fixed::ZERO, half_year).unwrap(),
            Fixed::from_int(102)
        );
        // 4% against 14%: -5%.
        assert_eq!(
            forward(spot, percent(4), percent(14), half_year).unwrap(),
            Fixed::from_int(95)
        );
        assert_eq!(
            forward(spot, percent(4), percent(4), half_year).unwrap(),
            spot
        );
        // At and after expiry no time is left: the forward is the spot.
        assert_eq!(years_to(NOW, NOW).unwrap(), Fixed::ZERO);
        assert_eq!(years_to(NOW, NOW - 1).unwrap(), Fixed::ZERO);
        assert_eq!(
            forward(spot, percent(4), Fixed::ZERO, Fixed::ZERO).unwrap(),
            spot
        );
        // 1 / (1 + 4% x 0.5) and, with a negative rate, a discount above 1.
        assert_eq!(
            discount(percent(4), half_year).unwrap(),
            Fixed::ONE.checked_div(percent(102)).unwrap()
        );
        assert!(discount(percent(-2), half_year).unwrap() > Fixed::ONE);
    }

    #[test]
    fn a_linear_series_without_a_book_is_marked_at_the_model_forward() {
        let state = state();
        let mark = mark_of(&state, &one_year_forward(), &Orders::new()).unwrap();
        assert_eq!(mark.index, Fixed::from_int(SPOT));
        assert!(!mark.index_stale);
        assert_eq!(mark.forward, Fixed::from_int(104_000));
        assert_eq!(mark.mark, Fixed::from_int(104_000));
        assert_eq!(mark.source, MarkSource::Model);
        assert_eq!(mark.quotes, ImpactQuotes::default());
        assert_eq!(
            linear_detail(&mark),
            (Fixed::from_int(104_000), Fixed::ZERO)
        );
    }

    #[test]
    fn a_stale_index_still_gives_a_mark_and_says_so() {
        let state = state();
        let later = NOW + HOUR;
        let mark = Marker::new(&state, &Orders::new(), later)
            .mark(&one_year_forward())
            .unwrap();
        assert!(mark.index_stale);
        assert_eq!(mark.index, Fixed::from_int(SPOT));
    }

    #[test]
    fn each_missing_input_is_its_own_error() {
        let none = Orders::new();
        let forward = one_year_forward();
        for payoff in [PayoffType::Binary, PayoffType::Categorical] {
            let series = series("b", payoff, None, NOW + YEAR_NS);
            assert_eq!(
                mark_of(&state(), &series, &none),
                Err(MarkError::NoMarkForPayoff)
            );
        }

        let mut cross = forward.clone();
        cross.underlying = "BTC/EUR".to_owned();
        assert_eq!(
            mark_of(&state(), &cross, &none),
            Err(MarkError::NoIndex("BTC/EUR".to_owned()))
        );
        let mut other = forward.clone();
        other.underlying = "ETH".to_owned();
        assert_eq!(
            mark_of(&state(), &other, &none),
            Err(MarkError::NoIndex("ETH".to_owned()))
        );
        assert_eq!(
            mark_of(&configured(), &forward, &none),
            Err(MarkError::IndexNotEstablished("BTC".to_owned()))
        );

        let mut no_usd = state();
        no_usd.marks.as_mut().unwrap().rates.remove("USD");
        assert_eq!(
            mark_of(&no_usd, &forward, &none),
            Err(MarkError::RateNotSet("USD".to_owned()))
        );
        let mut no_base = state();
        no_base.marks.as_mut().unwrap().rates.remove("BTC");
        assert_eq!(
            mark_of(&no_base, &forward, &none),
            Err(MarkError::RateNotSet("BTC".to_owned()))
        );

        let call = series("c", PayoffType::Call, Some(100_000), NOW + 30 * NS_PER_DAY);
        assert_eq!(
            mark_of(&state(), &call, &none),
            Err(MarkError::VolatilityUnavailable("BTC".to_owned()))
        );
        let no_strike = series("c", PayoffType::Call, None, NOW + 30 * NS_PER_DAY);
        assert_eq!(
            mark_of(&with_history(state()), &no_strike, &none),
            Err(MarkError::MissingStrike)
        );

        // A base rate so far above the quote's that the forward would be negative.
        let mut upside_down = state();
        upside_down
            .marks
            .as_mut()
            .unwrap()
            .rates
            .insert("BTC".to_owned(), Fixed::ONE);
        let far = series("f", PayoffType::Linear, None, NOW + 2 * YEAR_NS);
        assert!(matches!(
            mark_of(&upside_down, &far, &none),
            Err(MarkError::ArithmeticError(_))
        ));
    }

    #[test]
    fn a_side_quotes_only_once_it_holds_the_impact_notional() {
        let forward = Fixed::from_int(100);
        let notional = Fixed::from_int(1_000);
        let quotes = |resting: &[(Side, i128, u128)]| {
            Book::by_series(&orders("s", resting))
                .remove(&SeriesId::from("s".to_owned()))
                .unwrap_or_default()
                .impact(forward, notional)
                .unwrap()
        };
        // 1,000 USD at a forward of 100 is 10 units. The best bid holds 3: the quote is the
        // price at which the bids reach 10, two orders down.
        let book = quotes(&[
            (Side::Buy, 3, 99),
            (Side::Buy, 4, 98),
            (Side::Buy, 3, 97),
            (Side::Buy, 50, 90),
            (Side::Sell, 10, 101),
            (Side::Sell, 10, 105),
        ]);
        assert_eq!(book.bid, Some(Fixed::from_int(97)));
        assert_eq!(book.ask, Some(Fixed::from_int(101)));
        // A side that holds less in all has no quote.
        let thin = quotes(&[(Side::Buy, 9, 99), (Side::Sell, 10, 101)]);
        assert_eq!(thin.bid, None);
        assert_eq!(thin.ask, Some(Fixed::from_int(101)));
        assert_eq!(quotes(&[]), ImpactQuotes::default());

        // Orders of another series, on an outcome or with no size are not part of the book.
        let mut mixed = orders("s", &[(Side::Buy, 10, 99), (Side::Buy, 0, 100)]);
        mixed.extend(orders("other", &[(Side::Buy, 10, 100)]));
        let mut on_outcome = orders("outcome", &[(Side::Buy, 10, 100)]);
        for order in on_outcome.values_mut() {
            order.series_id = SeriesId::from("s".to_owned());
            order.outcome_id = Some("yes".to_owned().into());
        }
        mixed.extend(on_outcome);
        let books = Book::by_series(&mixed);
        assert_eq!(books.len(), 2, "one book per series with orders that count");
        let book = books[&SeriesId::from("s".to_owned())]
            .impact(forward, notional)
            .unwrap();
        assert_eq!(book.bid, Some(Fixed::from_int(99)));
    }

    #[test]
    fn a_liquid_book_sets_the_mark_within_the_band() {
        let state = state();
        let series = one_year_forward();
        let mark = |resting: &[(Side, i128, u128)]| {
            mark_of(&state, &series, &orders("forward", resting)).unwrap()
        };
        // The band is 1% of 104,000: 102,960 to 105,040, and a book may be 2,080 wide.
        let inside = mark(&[(Side::Buy, 1, 104_400), (Side::Sell, 1, 104_600)]);
        assert_eq!(inside.source, MarkSource::Book);
        assert_eq!(inside.quotes.bid, Some(Fixed::from_int(104_400)));
        assert_eq!(inside.quotes.ask, Some(Fixed::from_int(104_600)));
        assert!((inside.mark.raw() - 104_500 * SCALE).abs() <= 104_500);

        let above = mark(&[(Side::Buy, 1, 106_000), (Side::Sell, 1, 107_000)]);
        assert_eq!(above.source, MarkSource::Book);
        assert_eq!(above.mark, Fixed::from_int(105_040));
        let below = mark(&[(Side::Buy, 1, 100_000), (Side::Sell, 1, 101_000)]);
        assert_eq!(below.mark, Fixed::from_int(102_960));

        // Exactly twice the band apart is still liquid; a dollar more is not.
        let widest = mark(&[(Side::Buy, 1, 103_000), (Side::Sell, 1, 105_080)]);
        assert_eq!(widest.source, MarkSource::Book);
        let too_wide = mark(&[(Side::Buy, 1, 103_000), (Side::Sell, 1, 105_081)]);
        assert_eq!(too_wide.source, MarkSource::Model);
        assert_eq!(too_wide.mark, Fixed::from_int(104_000));
        assert_eq!(too_wide.quotes.ask, Some(Fixed::from_int(105_081)));

        let one_sided = mark(&[(Side::Buy, 1, 104_400)]);
        assert_eq!(one_sided.source, MarkSource::Model);
        // The book alone never moves the liquidation mark: only the average does.
        assert_eq!(
            linear_detail(&inside),
            (Fixed::from_int(104_000), Fixed::ZERO)
        );
    }

    #[test]
    fn the_basis_is_bounded_before_it_is_used() {
        let forward = Fixed::from_int(100);
        let quotes = |bid: i64, ask: i64| ImpactQuotes {
            bid: Some(Fixed::from_int(bid)),
            ask: Some(Fixed::from_int(ask)),
        };
        let band = percent(5);
        assert_eq!(
            observed_basis(quotes(101, 103), forward, band).unwrap(),
            Some(percent(2))
        );
        assert_eq!(
            observed_basis(quotes(108, 110), forward, band).unwrap(),
            Some(band)
        );
        assert_eq!(
            observed_basis(quotes(88, 90), forward, band).unwrap(),
            Some(percent(-5))
        );
        // A crossed book is as wide as it is crossed.
        assert_eq!(
            observed_basis(quotes(103, 101), forward, band).unwrap(),
            Some(percent(2))
        );
        assert_eq!(
            observed_basis(quotes(90, 101), forward, band).unwrap(),
            None
        );
    }

    #[test]
    fn the_basis_average_moves_by_the_documented_factor() {
        let band = percent(1);
        let mut average = BasisAverage {
            value: Fixed::ZERO,
            updated_at_ns: NOW,
        };
        // No time has passed: nothing moves, whatever the book shows.
        average.advance(Some(band), band, HOUR, NOW).unwrap();
        assert_eq!(average.value, Fixed::ZERO);
        // One time constant: 1 - 1/e of the way, 0.632120558829 of 1%.
        average.advance(Some(band), band, HOUR, NOW + HOUR).unwrap();
        assert!((average.value.raw() - 6_321_205_588).abs() <= 2);
        assert_eq!(average.updated_at_ns, NOW + HOUR);
        // Without a book it decays towards zero by the same factor: 1/e of it is left.
        let before = average.value;
        average.advance(None, band, HOUR, NOW + 2 * HOUR).unwrap();
        let left = before.checked_mul(fraction(367_879_441_171)).unwrap();
        assert!((average.value.raw() - left.raw()).abs() <= 2);
        // A band narrowed since then bounds it.
        let narrow = fraction(1_000_000_000);
        average.advance(None, narrow, HOUR, NOW + 2 * HOUR).unwrap();
        assert_eq!(average.value, narrow);
    }

    #[test]
    fn index_rounds_carry_the_average_into_the_liquidation_mark() {
        let mut state = state();
        let forward = one_year_forward();
        let expired = series("expired", PayoffType::Linear, None, NOW);
        let call = series("call", PayoffType::Call, Some(100_000), NOW + YEAR_NS);
        let all = [forward.clone(), expired, call];
        // 0.5% above the model: bid and ask around 104,520.
        let book = orders(
            "forward",
            &[(Side::Buy, 1, 104_420), (Side::Sell, 1, 104_620)],
        );

        state.update_basis_averages(all.iter(), &book, NOW);
        let basis = &state.mark_state().basis;
        assert_eq!(basis.len(), 1, "only the live Linear series has an average");
        assert_eq!(basis[&forward.series_id].value, Fixed::ZERO);

        // An hour later the forward has moved a little with the time to expiry; the average is
        // 1 - 1/e of the basis observed then.
        let later = NOW + HOUR;
        state.update_basis_averages(all.iter(), &book, later);
        let average = state.mark_state().basis[&forward.series_id];
        let mark = Marker::new(&state, &book, later).mark(&forward).unwrap();
        let observed = observed_basis(mark.quotes, mark.forward, percent(1))
            .unwrap()
            .unwrap();
        let expected = observed.checked_mul(fraction(632_120_558_829)).unwrap();
        assert!((average.value.raw() - expected.raw()).abs() <= 2);
        let (liquidation_mark, basis_average) = linear_detail(&mark);
        assert_eq!(basis_average, average.value);
        assert_eq!(
            liquidation_mark,
            mark.forward
                .checked_mul(Fixed::ONE.checked_add(average.value).unwrap())
                .unwrap()
        );
        assert!(liquidation_mark > mark.forward && liquidation_mark < mark.mark);

        // Running the same round twice changes nothing.
        let once = state.clone();
        state.update_basis_averages(all.iter(), &book, later);
        assert_eq!(state, once);

        // The book goes away: the average decays. The series expires: it is dropped.
        state.update_basis_averages(all.iter(), &Orders::new(), later + HOUR);
        let decayed = state.mark_state().basis[&forward.series_id].value;
        assert!(decayed > Fixed::ZERO && decayed < average.value);
        state.update_basis_averages(all.iter(), &Orders::new(), NOW + YEAR_NS);
        assert!(state.mark_state().basis.is_empty());
    }

    fn option_inputs(kind: OptionKind) -> OptionInputs {
        OptionInputs {
            option: Black76::new(
                kind,
                Fixed::from_int(100),
                Fixed::from_int(105),
                percent(99),
            )
            .unwrap(),
            model_stdev: percent(20),
            iv_band: percent(25),
        }
    }

    #[test]
    fn an_option_uses_the_implied_volatility_only_when_both_quotes_are_within_the_band() {
        for kind in [OptionKind::Call, OptionKind::Put] {
            let inputs = option_inputs(kind);
            let at = |stdev: i128| Some(inputs.option.price(percent(stdev)).unwrap());
            let model_price = inputs.option.price(percent(20)).unwrap();
            let marked = |bid: Option<Fixed>, ask: Option<Fixed>| {
                option_mark(&inputs, ImpactQuotes { bid, ask }).unwrap()
            };

            // Quotes at 22% and 24%: both within 25% of 20%, so the mark is priced at 23%.
            let (price, stdev, source) = marked(at(22), at(24));
            assert_eq!(source, MarkSource::BookImplied);
            assert!((stdev.raw() - percent(23).raw()).abs() <= 100_000);
            assert!(price > model_price);
            // The edges of the band, 15% and 25%, are inside it.
            assert_eq!(marked(at(16), at(24)).2, MarkSource::BookImplied);

            let model = (model_price, percent(20), MarkSource::Model);
            // One quote outside the band, on either side.
            assert_eq!(marked(at(22), at(30)), model);
            assert_eq!(marked(at(10), at(22)), model);
            // One-sided, and no book at all.
            assert_eq!(marked(at(22), None), model);
            assert_eq!(marked(None, at(22)), model);
            assert_eq!(marked(None, None), model);
            // A bid no volatility explains: below the intrinsic value, or above any value.
            let intrinsic = inputs.option.intrinsic().unwrap();
            let below = intrinsic.checked_sub(Fixed::from_raw(1)).unwrap();
            assert_eq!(marked(Some(below), at(22)), model);
            assert_eq!(marked(at(22), Some(Fixed::from_int(1_000))), model);
        }
    }

    #[test]
    fn an_option_is_marked_with_black_76_on_the_forward_in_volatility_time() {
        let state = with_history(state());
        // Thirty days ahead, all of weight 1: volatility time is 30 days.
        let expiry = NOW + 30 * NS_PER_DAY;
        let sigma = state
            .volatility("BTC", NOW)
            .unwrap()
            .estimate
            .sigma_used
            .unwrap();
        let years = years_to(NOW, expiry).unwrap();
        let model_forward = forward(Fixed::from_int(SPOT), percent(4), Fixed::ZERO, years).unwrap();
        let usd_discount = discount(percent(4), years).unwrap();
        let model_stdev = sigma
            .checked_mul(Fixed::from_int(30).sqrt().unwrap())
            .unwrap();

        for (payoff, kind) in [
            (PayoffType::Call, OptionKind::Call),
            (PayoffType::Put, OptionKind::Put),
        ] {
            let option = series("option", payoff, Some(102_000), expiry);
            let mark = mark_of(&state, &option, &Orders::new()).unwrap();
            let expected =
                Black76::new(kind, model_forward, Fixed::from_int(102_000), usd_discount)
                    .unwrap()
                    .price(model_stdev)
                    .unwrap();
            assert_eq!(mark.forward, model_forward);
            assert_eq!(mark.mark, expected);
            assert!(mark.mark > Fixed::ZERO);
            assert_eq!(mark.source, MarkSource::Model);
            assert_eq!(
                mark.detail,
                MarkDetail::Option {
                    volatility: sigma,
                    volatility_time: Fixed::from_int(30),
                    discount: usd_discount,
                }
            );
        }

        // A book quoting 10% more volatility on both sides moves the mark to it.
        let call = series("option", PayoffType::Call, Some(102_000), expiry);
        let priced = Black76::new(
            OptionKind::Call,
            model_forward,
            Fixed::from_int(102_000),
            usd_discount,
        )
        .unwrap();
        let richer = priced
            .price(model_stdev.checked_mul(percent(110)).unwrap())
            .unwrap();
        let dollars = u128::try_from(richer.raw() / SCALE).unwrap();
        let book = orders(
            "option",
            &[(Side::Buy, 1, dollars - 5), (Side::Sell, 1, dollars + 5)],
        );
        let from_book = mark_of(&state, &call, &book).unwrap();
        assert_eq!(from_book.source, MarkSource::BookImplied);
        let MarkDetail::Option { volatility, .. } = from_book.detail else {
            panic!("not an option mark");
        };
        assert!(volatility > sigma.checked_mul(percent(109)).unwrap());
        assert!(volatility < sigma.checked_mul(percent(111)).unwrap());

        // At expiry no time is left: the option is worth its intrinsic value at the spot.
        let expired = series("option", PayoffType::Call, Some(98_000), NOW);
        let at_expiry = mark_of(&state, &expired, &Orders::new()).unwrap();
        assert_eq!(at_expiry.mark, Fixed::from_int(2_000));
    }

    #[test]
    fn the_volatility_of_an_underlying_is_estimated_once_per_marker() {
        let state = with_history(state());
        let none = Orders::new();
        let mut marker = Marker::new(&state, &none, NOW);
        let call = series("c", PayoffType::Call, Some(100_000), NOW + 30 * NS_PER_DAY);
        let put = series("p", PayoffType::Put, Some(100_000), NOW + 30 * NS_PER_DAY);
        marker.mark(&call).unwrap();
        marker.mark(&put).unwrap();
        assert_eq!(marker.volatilities.len(), 1);
    }

    #[test]
    fn the_first_rate_applies_and_every_later_change_waits() {
        let mut state = configured();
        assert_eq!(
            state.set_money_market_rate(" usd ", percent(4), admin(), NOW),
            Ok(RiskChangeOutcome::Applied)
        );
        assert_eq!(state.mark_state().rates["USD"], percent(4));
        let audited = state.audit.len();
        assert_eq!(
            state.set_money_market_rate("USD", percent(4), admin(), NOW),
            Ok(RiskChangeOutcome::Applied)
        );
        assert_eq!(
            state.audit.len(),
            audited,
            "an unchanged rate audits nothing"
        );

        // Up or down, a later change waits.
        for to in [percent(5), percent(3)] {
            let Ok(RiskChangeOutcome::Pending { action_id, .. }) =
                state.set_money_market_rate("USD", to, admin(), NOW)
            else {
                panic!("a later change must wait");
            };
            assert_eq!(
                state.pending[&action_id].action,
                TimelockedAction::ChangeMoneyMarketRate {
                    currency: "USD".to_owned(),
                    from: percent(4),
                    to,
                }
            );
            assert_eq!(state.pending.len(), 1, "one pending change per currency");
        }
        assert_eq!(state.mark_state().rates["USD"], percent(4));
        let action_id = *state.pending.keys().next().unwrap();
        assert!(matches!(
            state.execute_action(action_id, &not_controller, admin(), NOW),
            Err(RiskError::TimelockNotExpired { .. })
        ));
        state
            .execute_action(action_id, &not_controller, admin(), AFTER)
            .unwrap();
        assert_eq!(state.mark_state().rates["USD"], percent(3));

        // Bounds and the shape of a currency code.
        assert!(state
            .set_money_market_rate("EUR", percent(-5), admin(), NOW)
            .is_ok());
        assert!(state
            .set_money_market_rate("TRY", percent(100), admin(), NOW)
            .is_ok());
        for out in [fraction(-50_000_000_001), fraction(SCALE + 1)] {
            assert!(matches!(
                state.set_money_market_rate("JPY", out, admin(), NOW),
                Err(RiskError::InvalidParameter { .. })
            ));
        }
        for code in ["", "BTC/USD", "ABCDEFGHIJKLMNOPQ"] {
            assert!(matches!(
                state.set_money_market_rate(code, percent(1), admin(), NOW),
                Err(RiskError::InvalidParameter { .. })
            ));
        }
    }

    #[test]
    fn a_rate_change_is_rejected_if_the_rate_moved_meanwhile() {
        let mut state = state();
        let Ok(RiskChangeOutcome::Pending { action_id, .. }) =
            state.set_money_market_rate("USD", percent(5), admin(), NOW)
        else {
            panic!("a later change must wait");
        };
        state
            .marks
            .as_mut()
            .unwrap()
            .rates
            .insert("USD".to_owned(), percent(6));
        assert!(matches!(
            state.execute_action(action_id, &not_controller, admin(), AFTER),
            Err(RiskError::ActionNoLongerValid(_))
        ));
        assert_eq!(state.mark_state().rates["USD"], percent(6));
    }

    #[test]
    fn mark_parameters_tighten_at_once_and_loosen_through_the_timelock() {
        let mut state = configured();
        let defaults = MarkParams::default();
        defaults.validate().unwrap();
        assert_eq!(state.mark_params("BTC"), defaults);
        assert!(matches!(
            state.set_mark_params("ETH", defaults.clone(), admin(), NOW),
            Err(RiskError::UnknownUnderlying(_))
        ));
        assert_eq!(
            state.set_mark_params("btc", defaults.clone(), admin(), NOW),
            Ok(RiskChangeOutcome::Applied)
        );

        // Each parameter, loosened alone against the defaults, waits.
        let looser = [
            MarkParams {
                mark_band: percent(2),
                ..defaults.clone()
            },
            MarkParams {
                iv_band: percent(30),
                ..defaults.clone()
            },
            MarkParams {
                impact_notional: Fixed::from_int(5_000),
                ..defaults.clone()
            },
            MarkParams {
                basis_time_constant_ns: HOUR / 2,
                ..defaults.clone()
            },
        ];
        for params in looser {
            assert!(!params.tightens(&defaults));
            let Ok(RiskChangeOutcome::Pending { action_id, .. }) =
                state.set_mark_params("BTC", params.clone(), admin(), NOW)
            else {
                panic!("a loosening must wait, also the first time parameters are set");
            };
            assert_eq!(
                state.pending[&action_id].action,
                TimelockedAction::ChangeMarkParams {
                    underlying: "BTC".to_owned(),
                    from: defaults.clone(),
                    to: params,
                }
            );
            assert_eq!(state.pending.len(), 1, "one pending change per underlying");
        }
        assert_eq!(state.mark_params("BTC"), defaults);

        // A tightening applies and withdraws the pending loosening.
        let tighter = MarkParams {
            mark_band: fraction(5_000_000_000),
            iv_band: percent(20),
            impact_notional: Fixed::from_int(20_000),
            basis_time_constant_ns: 2 * HOUR,
        };
        assert_eq!(
            state.set_mark_params("BTC", tighter.clone(), admin(), NOW),
            Ok(RiskChangeOutcome::Applied)
        );
        assert_eq!(state.mark_params("BTC"), tighter);
        assert!(state.pending.is_empty());

        // Back to the defaults is a loosening now: through the timelock, then in force.
        let Ok(RiskChangeOutcome::Pending { action_id, .. }) =
            state.set_mark_params("BTC", defaults.clone(), admin(), NOW)
        else {
            panic!("a loosening must wait");
        };
        state
            .execute_action(action_id, &not_controller, admin(), AFTER)
            .unwrap();
        assert_eq!(state.mark_params("BTC"), defaults);

        // A pending change does not apply on top of parameters nobody reviewed it against.
        let Ok(RiskChangeOutcome::Pending { action_id, .. }) = state.set_mark_params(
            "BTC",
            MarkParams {
                mark_band: percent(2),
                ..defaults.clone()
            },
            admin(),
            AFTER,
        ) else {
            panic!("a loosening must wait");
        };
        state
            .marks
            .as_mut()
            .unwrap()
            .params
            .insert("BTC".to_owned(), tighter.clone());
        assert!(matches!(
            state.execute_action(
                action_id,
                &not_controller,
                admin(),
                AFTER + DEFAULT_TIMELOCK_DURATION_NS
            ),
            Err(RiskError::ActionNoLongerValid(_))
        ));
        assert_eq!(state.mark_params("BTC"), tighter);
    }

    #[test]
    fn mark_parameters_are_bounded() {
        let defaults = MarkParams::default();
        let out_of_bounds = [
            MarkParams {
                mark_band: fraction(999_999_999),
                ..defaults.clone()
            },
            MarkParams {
                mark_band: fraction(100_000_000_001),
                ..defaults.clone()
            },
            MarkParams {
                iv_band: fraction(49_999_999_999),
                ..defaults.clone()
            },
            MarkParams {
                iv_band: fraction(SCALE + 1),
                ..defaults.clone()
            },
            MarkParams {
                impact_notional: Fixed::from_int(99),
                ..defaults.clone()
            },
            MarkParams {
                impact_notional: Fixed::from_int(10_000_001),
                ..defaults.clone()
            },
        ];
        for params in out_of_bounds {
            assert!(matches!(
                params.validate(),
                Err(RiskError::OutOfBounds { .. })
            ));
        }
        for time_constant in [5 * 60 * 1_000_000_000 - 1, 24 * HOUR + 1] {
            let params = MarkParams {
                basis_time_constant_ns: time_constant,
                ..defaults.clone()
            };
            assert!(matches!(
                params.validate(),
                Err(RiskError::InvalidParameter { .. })
            ));
        }
        let at_the_bounds = MarkParams {
            mark_band: percent(10),
            iv_band: Fixed::ONE,
            impact_notional: Fixed::from_int(100),
            basis_time_constant_ns: 24 * HOUR,
        };
        at_the_bounds.validate().unwrap();
    }

    #[test]
    fn a_phase_two_state_decodes_without_marks() {
        /// `RiskState` as phase 2 persisted it, before `marks`.
        #[derive(CandidType)]
        struct PhaseTwoRiskState {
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
        }
        let mut current = state();
        current.marks = None;
        let blob = encode_one(PhaseTwoRiskState {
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
        })
        .unwrap();
        let decoded: RiskState = decode_one(&blob).unwrap();
        assert_eq!(decoded, current);
        assert_eq!(decoded.marks, None);
        assert!(decoded.mark_state().rates.is_empty());
        assert_eq!(decoded.mark_params("BTC"), MarkParams::default());

        // And with marks, the state survives its own encoding.
        let with_marks = state();
        let round_trip: RiskState = decode_one(&encode_one(&with_marks).unwrap()).unwrap();
        assert_eq!(round_trip, with_marks);
    }
}
