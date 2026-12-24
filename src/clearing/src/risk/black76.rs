//! Black-76 option prices and the implied-volatility solver, in fixed point, for the option marks
//! of `docs/risk/margin-model.md`, section 5.2 (phase 3 plan, sections 2.2 and 2.3).
//!
//! Volatility enters as the **total standard deviation** `stdev = sigma x sqrt(time)`, the
//! standard deviation of the log of the underlying at expiry. The caller measures time in
//! volatility time (section 6.3 of the design) in whatever unit its `sigma` uses, so this module
//! knows nothing about days or years. Prices are per unit of the underlying, in the unit of the
//! forward.

use crate::risk::{
    fixed::{Fixed, FixedError},
    normal::{norm_cdf, norm_pdf},
};

/// The largest total standard deviation the solver looks for. A 300% annual volatility over two
/// years is about 4.2; at 8 an at-the-money option is worth 99.99% of its upper bound.
pub const MAX_STDEV: Fixed = Fixed::from_int(8);

/// The solver stops when a step is at most this long: `10^-10`.
const STDEV_TOLERANCE: Fixed = Fixed::from_raw(100);

/// The solver stops when the price it reproduces is within this fraction of the discounted
/// forward of the price it was given: `10^-10`.
const PRICE_TOLERANCE: Fixed = Fixed::from_raw(100);

/// Iterations after which the solver gives up. Halving the bracket alone reaches
/// [`STDEV_TOLERANCE`] in 37 steps; the worst case measured over the tests is 16.
const MAX_ITERATIONS: u32 = 100;

/// Which side of the strike pays.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OptionKind {
    /// Pays `max(underlying - strike, 0)`.
    Call,
    /// Pays `max(strike - underlying, 0)`.
    Put,
}

/// Why an option could not be priced or its volatility implied.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Black76Error {
    /// The forward is not strictly positive.
    NonPositiveForward,
    /// The strike is not strictly positive.
    NonPositiveStrike,
    /// The discount factor is not strictly positive.
    DiscountOutOfRange,
    /// The total standard deviation is negative.
    NegativeStdev,
    /// The price is below the discounted intrinsic value: no volatility explains it.
    PriceBelowIntrinsic,
    /// The price is above the option's value at [`MAX_STDEV`].
    PriceAboveBound,
    /// The solver did not reach its tolerance within its iteration cap.
    NotConverged,
    /// A fixed-point operation failed.
    Arithmetic(FixedError),
}

impl From<FixedError> for Black76Error {
    fn from(error: FixedError) -> Self {
        Self::Arithmetic(error)
    }
}

/// A European option on a forward, priced with Black's 1976 model.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Black76 {
    kind: OptionKind,
    forward: Fixed,
    strike: Fixed,
    discount: Fixed,
    /// `ln(forward / strike)`, computed once.
    log_moneyness: Fixed,
}

impl Black76 {
    /// An option of `kind` struck at `strike` on an underlying whose forward to expiry is
    /// `forward`, with `discount` the value today of one unit paid at expiry.
    ///
    /// Fails when the forward, the strike or the discount is not strictly positive, or when
    /// `forward / strike` is zero at 12 decimals. The discount may exceed 1: a negative rate makes
    /// one unit at expiry worth more than one today.
    pub fn new(
        kind: OptionKind,
        forward: Fixed,
        strike: Fixed,
        discount: Fixed,
    ) -> Result<Self, Black76Error> {
        if forward <= Fixed::ZERO {
            return Err(Black76Error::NonPositiveForward);
        }
        if strike <= Fixed::ZERO {
            return Err(Black76Error::NonPositiveStrike);
        }
        if discount <= Fixed::ZERO {
            return Err(Black76Error::DiscountOutOfRange);
        }
        Ok(Self {
            kind,
            forward,
            strike,
            discount,
            log_moneyness: forward.checked_div(strike)?.ln()?,
        })
    }

    /// The discounted value of exercising at the forward: the option's value at zero volatility
    /// and its lower bound at any other.
    pub fn intrinsic(&self) -> Result<Fixed, Black76Error> {
        let payoff = match self.kind {
            OptionKind::Call => self.forward.checked_sub(self.strike)?,
            OptionKind::Put => self.strike.checked_sub(self.forward)?,
        };
        Ok(self.discount.checked_mul(payoff.max(Fixed::ZERO))?)
    }

    /// The option's price at a total standard deviation `stdev`:
    /// `discount x (forward x N(d1) - strike x N(d2))` for a call and
    /// `discount x (strike x N(-d2) - forward x N(-d1))` for a put, with
    /// `d1 = ln(forward / strike) / stdev + stdev / 2` and `d2 = d1 - stdev`.
    ///
    /// Never below [`Self::intrinsic`]: where rounding would take it there, the intrinsic value is
    /// returned. The absolute error stays below `5 x 10^-11` of the larger of the forward and the
    /// strike, plus two raw units.
    pub fn price(&self, stdev: Fixed) -> Result<Fixed, Black76Error> {
        let intrinsic = self.intrinsic()?;
        let Some((d1, d2)) = self.d1_d2(stdev)? else {
            return Ok(intrinsic);
        };
        let undiscounted = match self.kind {
            OptionKind::Call => self
                .forward
                .checked_mul(norm_cdf(d1)?)?
                .checked_sub(self.strike.checked_mul(norm_cdf(d2)?)?)?,
            OptionKind::Put => self
                .strike
                .checked_mul(norm_cdf(negated(d2)?)?)?
                .checked_sub(self.forward.checked_mul(norm_cdf(negated(d1)?)?)?)?,
        };
        Ok(self.discount.checked_mul(undiscounted)?.max(intrinsic))
    }

    /// The derivative of [`Self::price`] with respect to `stdev`:
    /// `discount x forward x n(d1)`, the same for a call and a put. At zero `stdev` it is the
    /// limit of that expression: zero unless the strike is the forward.
    pub fn vega(&self, stdev: Fixed) -> Result<Fixed, Black76Error> {
        let d1 = match self.d1_d2(stdev)? {
            Some((d1, _)) => d1,
            None if self.forward == self.strike => Fixed::ZERO,
            None => return Ok(Fixed::ZERO),
        };
        Ok(self
            .discount
            .checked_mul(self.forward)?
            .checked_mul(norm_pdf(d1)?)?)
    }

    /// The total standard deviation at which [`Self::price`] gives `price`, within the solver's
    /// tolerances: the reproduced price is within `10^-10` of the discounted forward, or the last
    /// step was at most `10^-10`.
    ///
    /// The search is Newton's method kept inside a bracket (`rtsafe` of Numerical Recipes): it
    /// starts at the inflection point `sqrt(2 x |ln(forward / strike)|)` (Manaster and Koehler),
    /// and takes the midpoint of the bracket instead of a Newton step that would leave it or that
    /// is not shrinking fast enough. It always ends: after at most [`MAX_ITERATIONS`] iterations
    /// it fails with [`Black76Error::NotConverged`].
    ///
    /// Zero for a price equal to the intrinsic value. Fails with
    /// [`Black76Error::PriceBelowIntrinsic`] below it and with
    /// [`Black76Error::PriceAboveBound`] above the value at [`MAX_STDEV`]. Far from the money the
    /// price hardly depends on the volatility, so many values reproduce it: the one returned is
    /// one of them, not necessarily the one the price was computed from.
    pub fn implied_stdev(&self, price: Fixed) -> Result<Fixed, Black76Error> {
        self.solve(price).map(|(stdev, _)| stdev)
    }

    /// [`Self::implied_stdev`] with the number of iterations it took.
    fn solve(&self, price: Fixed) -> Result<(Fixed, u32), Black76Error> {
        let intrinsic = self.intrinsic()?;
        if price < intrinsic {
            return Err(Black76Error::PriceBelowIntrinsic);
        }
        if price == intrinsic {
            return Ok((Fixed::ZERO, 0));
        }
        if price > self.price(MAX_STDEV)? {
            return Err(Black76Error::PriceAboveBound);
        }
        let tolerance = self
            .discount
            .checked_mul(self.forward)?
            .checked_mul(PRICE_TOLERANCE)?;
        let two = Fixed::from_int(2);

        let mut bracket = Bracket {
            low: Fixed::ZERO,
            high: MAX_STDEV,
        };
        let mut stdev = two
            .checked_mul(self.log_moneyness.checked_abs()?)?
            .sqrt()?
            .min(MAX_STDEV);
        let mut last_step = MAX_STDEV;
        let mut step_before_last = MAX_STDEV;
        for iteration in 1..=MAX_ITERATIONS {
            let excess = self.price(stdev)?.checked_sub(price)?;
            if excess.checked_abs()? <= tolerance {
                return Ok((stdev, iteration));
            }
            if excess < Fixed::ZERO {
                bracket.low = stdev;
            } else {
                bracket.high = stdev;
            }
            let next = match self.newton(stdev, excess)? {
                Some(candidate)
                    if bracket.contains(candidate)
                        && two.checked_mul(candidate.checked_sub(stdev)?.checked_abs()?)?
                            <= step_before_last =>
                {
                    candidate
                }
                _ => bracket.midpoint()?,
            };
            step_before_last = last_step;
            last_step = next.checked_sub(stdev)?.checked_abs()?;
            if last_step <= STDEV_TOLERANCE {
                return Ok((next, iteration));
            }
            stdev = next;
        }
        Err(Black76Error::NotConverged)
    }

    /// The Newton step from `stdev`, where the price exceeds its target by `excess`. `None` where
    /// the price does not respond to the volatility.
    fn newton(&self, stdev: Fixed, excess: Fixed) -> Result<Option<Fixed>, Black76Error> {
        let vega = self.vega(stdev)?;
        if vega == Fixed::ZERO {
            return Ok(None);
        }
        Ok(Some(stdev.checked_sub(excess.checked_div(vega)?)?))
    }

    /// `d1` and `d2`, or `None` at zero `stdev`, where they have no finite value off the money.
    fn d1_d2(&self, stdev: Fixed) -> Result<Option<(Fixed, Fixed)>, Black76Error> {
        if stdev < Fixed::ZERO {
            return Err(Black76Error::NegativeStdev);
        }
        if stdev == Fixed::ZERO {
            return Ok(None);
        }
        let d1 = self
            .log_moneyness
            .checked_div(stdev)?
            .checked_add(stdev.checked_div_int(2)?)?;
        Ok(Some((d1, d1.checked_sub(stdev)?)))
    }
}

/// The values of `stdev` the solver still considers: the price is below its target at `low` and
/// at or above it at `high`.
struct Bracket {
    low: Fixed,
    high: Fixed,
}

impl Bracket {
    fn contains(&self, stdev: Fixed) -> bool {
        self.low < stdev && stdev < self.high
    }

    fn midpoint(&self) -> Result<Fixed, FixedError> {
        self.low
            .checked_add(self.high.checked_sub(self.low)?.checked_div_int(2)?)
    }
}

fn negated(value: Fixed) -> Result<Fixed, FixedError> {
    Fixed::ZERO.checked_sub(value)
}

#[cfg(test)]
mod tests {
    use OptionKind::{Call, Put};

    use super::{Black76, Black76Error, OptionKind, MAX_ITERATIONS, MAX_STDEV};
    use crate::risk::fixed::{Fixed, FixedError, SCALE};

    /// Forwards from a currency worth less than a cent to a coin worth a hundred thousand.
    const FORWARDS: [i128; 4] = [
        6_500_000_000,
        1_080_000_000_000,
        3_000 * SCALE,
        100_000 * SCALE,
    ];
    /// Strikes as thousandths of the forward, from deep in the money to deep out of it.
    const STRIKES_PER_MILLE: [i128; 9] = [200, 700, 950, 990, 1_000, 1_010, 1_050, 1_400, 5_000];
    const STDEVS: [i128; 8] = [
        1_000_000_000,
        20_000_000_000,
        100_000_000_000,
        400_000_000_000,
        800_000_000_000,
        1_500_000_000_000,
        4_000_000_000_000,
        7_900_000_000_000,
    ];
    const DISCOUNTS: [i128; 2] = [SCALE, 961_538_461_538];

    fn option(kind: OptionKind, forward: i128, strike: i128, discount: i128) -> Black76 {
        Black76::new(
            kind,
            Fixed::from_raw(forward),
            Fixed::from_raw(strike),
            Fixed::from_raw(discount),
        )
        .unwrap()
    }

    /// Every pair of a call and a put of the grid, with its forward and strike.
    fn grid() -> Vec<(Black76, Black76, i128, i128)> {
        let mut pairs = Vec::new();
        for forward in FORWARDS {
            for per_mille in STRIKES_PER_MILLE {
                for discount in DISCOUNTS {
                    let strike = forward * per_mille / 1_000;
                    pairs.push((
                        option(Call, forward, strike, discount),
                        option(Put, forward, strike, discount),
                        forward,
                        strike,
                    ));
                }
            }
        }
        pairs
    }

    /// The documented error bound of a price: `5 x 10^-11` of the larger of forward and strike,
    /// plus two raw units.
    fn price_tolerance(forward: i128, strike: i128) -> i128 {
        forward.max(strike) / 20_000_000_000 + 2
    }

    fn assert_close(actual: Fixed, expected_raw: i128, tolerance_raw: i128) {
        let diff = (actual.raw() - expected_raw).abs();
        assert!(
            diff <= tolerance_raw,
            "expected {expected_raw}, got {}, diff {diff} above {tolerance_raw}",
            actual.raw()
        );
    }

    #[test]
    fn prices_match_the_textbook_example() {
        // Hull, "Options, Futures, and Other Derivatives", the European put on a crude oil
        // future: F = 20, K = 20, r = 9%, T = 4 months, sigma = 25%. The book gives 1.12.
        // stdev = 0.25 x sqrt(1/3), discount = e^-0.03.
        let discount = Fixed::from_raw(-30_000_000_000).exp().unwrap();
        assert_close(discount, 970_445_533_549, 10);
        let stdev = Fixed::from_raw(250_000_000_000)
            .checked_mul(Fixed::ONE.checked_div_int(3).unwrap().sqrt().unwrap())
            .unwrap();
        let put = option(Put, 20 * SCALE, 20 * SCALE, discount.raw());
        let price = put.price(stdev).unwrap();
        assert_close(price, 1_120_000_000_000, 5_000_000_000);
        // The same price to 12 decimals: 1.116641456559.
        assert_close(
            price,
            1_116_641_456_559,
            price_tolerance(20 * SCALE, 20 * SCALE),
        );
    }

    #[test]
    fn prices_match_reference_values() {
        // (kind, forward, strike, stdev, discount, price), the price computed independently with
        // 60 significant digits and rounded to 12 decimals.
        let cases: [(OptionKind, i128, i128, i128, i128, i128); 10] = [
            (
                Call,
                100 * SCALE,
                100 * SCALE,
                200_000_000_000,
                SCALE,
                7_965_567_455_406,
            ),
            (
                Put,
                100 * SCALE,
                100 * SCALE,
                200_000_000_000,
                SCALE,
                7_965_567_455_406,
            ),
            (
                Call,
                100_000 * SCALE,
                120_000 * SCALE,
                350_000_000_000,
                970_000_000_000,
                7_062_963_815_553_980,
            ),
            (
                Put,
                100_000 * SCALE,
                80_000 * SCALE,
                350_000_000_000,
                970_000_000_000,
                4_775_962_595_029_428,
            ),
            (
                Call,
                1_080_000_000_000,
                1_050_000_000_000,
                40_000_000_000,
                990_000_000_000,
                35_681_050_938,
            ),
            (
                Put,
                1_080_000_000_000,
                1_100_000_000_000,
                40_000_000_000,
                990_000_000_000,
                28_899_074_590,
            ),
            (
                Call,
                6_500_000_000,
                7_000_000_000,
                100_000_000_000,
                SCALE,
                89_784_039,
            ),
            (
                Call,
                3_000 * SCALE,
                1_500 * SCALE,
                1_500_000_000_000,
                950_000_000_000,
                1_977_635_310_234_155,
            ),
            (
                Put,
                3_000 * SCALE,
                9_000 * SCALE,
                1_500_000_000_000,
                950_000_000_000,
                6_554_060_015_007_638,
            ),
            // So far out of the money that the value, 1.9 x 10^-15, is zero at 12 decimals.
            (Call, 100 * SCALE, 150 * SCALE, 50_000_000_000, SCALE, 0),
        ];
        for (kind, forward, strike, stdev, discount, expected) in cases {
            let price = option(kind, forward, strike, discount)
                .price(Fixed::from_raw(stdev))
                .unwrap();
            assert_close(price, expected, price_tolerance(forward, strike));
        }
    }

    #[test]
    fn a_call_less_a_put_is_the_discounted_forward_less_the_strike() {
        for (call, put, forward, strike) in grid() {
            let parity = call.intrinsic().unwrap().raw() - put.intrinsic().unwrap().raw();
            for stdev in STDEVS {
                let stdev = Fixed::from_raw(stdev);
                let difference = call.price(stdev).unwrap().raw() - put.price(stdev).unwrap().raw();
                assert!(
                    (difference - parity).abs() <= 2,
                    "parity off by {} at forward {forward}, strike {strike}",
                    difference - parity
                );
            }
        }
    }

    #[test]
    fn the_price_is_the_intrinsic_value_at_zero_stdev_and_grows_with_it() {
        for (call, put, forward, strike) in grid() {
            for option in [call, put] {
                let mut previous = option.price(Fixed::ZERO).unwrap();
                assert_eq!(previous, option.intrinsic().unwrap());
                for stdev in STDEVS {
                    let price = option.price(Fixed::from_raw(stdev)).unwrap();
                    // Rounding may take a price a hair below the one before, never more.
                    assert!(
                        price.raw() + price_tolerance(forward, strike) >= previous.raw(),
                        "price fell from {previous} to {price} at stdev {stdev}"
                    );
                    previous = price;
                }
            }
        }
        let call = option(Call, 110 * SCALE, 100 * SCALE, 900_000_000_000);
        assert_eq!(call.intrinsic().unwrap(), Fixed::from_int(9));
        let put = option(Put, 110 * SCALE, 100 * SCALE, 900_000_000_000);
        assert_eq!(put.intrinsic().unwrap(), Fixed::ZERO);
    }

    #[test]
    fn vega_is_the_slope_of_the_price() {
        // At the money, stdev 0.2: d1 = 0.1 and n(0.1) = 0.396952547477.
        let call = option(Call, 100 * SCALE, 100 * SCALE, SCALE);
        let stdev = Fixed::from_raw(200_000_000_000);
        assert_close(call.vega(stdev).unwrap(), 39_695_254_747_700, 1_000);
        assert_eq!(
            call.vega(stdev).unwrap(),
            option(Put, 100 * SCALE, 100 * SCALE, SCALE)
                .vega(stdev)
                .unwrap()
        );

        // Against the slope between two prices 2 x 10^-4 apart, over the grid.
        let bump = Fixed::from_raw(100_000_000);
        for (call, _, forward, _) in grid() {
            for stdev in STDEVS.into_iter().filter(|s| *s > bump.raw()) {
                let stdev = Fixed::from_raw(stdev);
                let up = call.price(stdev.checked_add(bump).unwrap()).unwrap();
                let down = call.price(stdev.checked_sub(bump).unwrap()).unwrap();
                let slope = up
                    .checked_sub(down)
                    .unwrap()
                    .checked_div(bump.checked_add(bump).unwrap())
                    .unwrap();
                // The slope carries the price error divided by the bump, and the curvature.
                assert_close(
                    call.vega(stdev).unwrap(),
                    slope.raw(),
                    forward / 100_000 + 20_000,
                );
            }
        }

        // At zero stdev only an option struck at the forward responds to volatility.
        assert_close(call.vega(Fixed::ZERO).unwrap(), 39_894_228_040_100, 1_000);
        let off_the_money = option(Call, 100 * SCALE, 101 * SCALE, SCALE);
        assert_eq!(off_the_money.vega(Fixed::ZERO).unwrap(), Fixed::ZERO);
        // One raw unit off the strike: the ratio rounds to 1 at 12 decimals, the limit is still 0.
        let just_off = option(Call, 100 * SCALE + 1, 100 * SCALE, SCALE);
        assert_eq!(just_off.vega(Fixed::ZERO).unwrap(), Fixed::ZERO);
    }

    #[test]
    fn the_implied_stdev_reproduces_the_price() {
        // From a price to a volatility and back: within the solver's 10^-10 of the discounted
        // forward, plus the error of one price.
        let mut worst_iterations = 0;
        for (call, put, forward, strike) in grid() {
            for option in [call, put] {
                for stdev in STDEVS {
                    let price = option.price(Fixed::from_raw(stdev)).unwrap();
                    let (implied, iterations) = option.solve(price).unwrap();
                    worst_iterations = worst_iterations.max(iterations);
                    assert!(implied >= Fixed::ZERO && implied <= MAX_STDEV);
                    assert_close(
                        option.price(implied).unwrap(),
                        price.raw(),
                        forward / 10_000_000_000 + price_tolerance(forward, strike),
                    );
                }
            }
        }
        // Newton's method needs a handful of steps; the cap is never in sight.
        assert!(worst_iterations <= MAX_ITERATIONS / 4, "{worst_iterations}");
    }

    #[test]
    fn the_implied_stdev_recovers_the_volatility_where_the_price_depends_on_it() {
        // From a volatility to a price and back. The solver stops within 10^-10 of the forward in
        // price, so the volatility is recovered to that divided by the vega per unit of forward:
        // where the vega is at least a tenth of the forward, to 10^-8.
        let mut checked = 0;
        for (call, put, forward, _) in grid() {
            for option in [call, put] {
                for stdev in STDEVS {
                    let stdev = Fixed::from_raw(stdev);
                    if option.vega(stdev).unwrap().raw() < forward / 10 {
                        continue;
                    }
                    let price = option.price(stdev).unwrap();
                    assert_close(option.implied_stdev(price).unwrap(), stdev.raw(), 10_000);
                    checked += 1;
                }
            }
        }
        assert!(checked > 100, "{checked}");
    }

    #[test]
    fn prices_no_volatility_explains_are_rejected() {
        let call = option(Call, 110 * SCALE, 100 * SCALE, SCALE);
        // Intrinsic value 10: exactly that is zero volatility, less is impossible.
        assert_eq!(
            call.implied_stdev(Fixed::from_int(10)).unwrap(),
            Fixed::ZERO
        );
        assert_eq!(
            call.implied_stdev(Fixed::from_raw(10 * SCALE - 1)),
            Err(Black76Error::PriceBelowIntrinsic)
        );
        assert_eq!(
            call.implied_stdev(Fixed::from_int(-1)),
            Err(Black76Error::PriceBelowIntrinsic)
        );
        // A call is never worth more than the forward, a put never more than the strike.
        assert_eq!(
            call.implied_stdev(Fixed::from_int(110)),
            Err(Black76Error::PriceAboveBound)
        );
        let put = option(Put, 110 * SCALE, 100 * SCALE, SCALE);
        assert_eq!(
            put.implied_stdev(Fixed::from_int(100)),
            Err(Black76Error::PriceAboveBound)
        );
        // The value at the largest stdev is still found.
        let at_bound = call.price(MAX_STDEV).unwrap();
        let implied = call.implied_stdev(at_bound).unwrap();
        assert_close(
            call.price(implied).unwrap(),
            at_bound.raw(),
            110 * SCALE / 10_000_000_000 + 2,
        );
    }

    #[test]
    fn inputs_are_validated() {
        let new = |forward: i128, strike: i128, discount: i128| {
            Black76::new(
                Call,
                Fixed::from_raw(forward),
                Fixed::from_raw(strike),
                Fixed::from_raw(discount),
            )
        };
        assert_eq!(new(0, SCALE, SCALE), Err(Black76Error::NonPositiveForward));
        assert_eq!(
            new(-SCALE, SCALE, SCALE),
            Err(Black76Error::NonPositiveForward)
        );
        assert_eq!(new(SCALE, 0, SCALE), Err(Black76Error::NonPositiveStrike));
        assert_eq!(new(SCALE, SCALE, 0), Err(Black76Error::DiscountOutOfRange));
        assert_eq!(
            new(SCALE, SCALE, -SCALE),
            Err(Black76Error::DiscountOutOfRange)
        );
        assert!(
            new(SCALE, SCALE, SCALE + SCALE / 20).is_ok(),
            "a negative rate gives a discount above 1"
        );
        // A forward so far below the strike that their ratio is zero at 12 decimals.
        assert_eq!(
            new(1, 2 * SCALE, SCALE),
            Err(Black76Error::Arithmetic(FixedError::NonPositiveLog))
        );
        let call = new(SCALE, SCALE, SCALE).unwrap();
        assert_eq!(
            call.price(Fixed::from_raw(-1)),
            Err(Black76Error::NegativeStdev)
        );
        assert_eq!(
            call.vega(Fixed::from_raw(-1)),
            Err(Black76Error::NegativeStdev)
        );
    }
}
