//! Risk parameters, their defaults and their hard bounds (`docs/risk/margin-model.md`, sections 12
//! and 13).
//!
//! Bounds are constants: no caller, administrator or controller, can set a value outside them
//! through the API.

use candid::{CandidType, Principal};
use serde::{Deserialize, Serialize};
use shared::types::AssetId;

use crate::{
    api::risk::errors::RiskError,
    risk::fixed::{Fixed, FixedError},
};

/// Inclusive `[min, max]` bounds of a parameter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bounds {
    pub min: Fixed,
    pub max: Fixed,
}

impl Bounds {
    /// Rejects `value` outside the bounds, naming the parameter.
    pub fn check(self, parameter: &str, value: Fixed) -> Result<(), RiskError> {
        if value < self.min || value > self.max {
            return Err(RiskError::OutOfBounds {
                parameter: parameter.to_owned(),
                min: self.min.to_decimal().unwrap_or_default(),
                max: self.max.to_decimal().unwrap_or_default(),
            });
        }
        Ok(())
    }
}

pub const LAMBDA_BOUNDS: Bounds = Bounds {
    min: Fixed::from_raw(800_000_000_000),
    max: Fixed::from_raw(995_000_000_000),
};
pub const WEEKEND_WEIGHT_BOUNDS: Bounds = Bounds {
    min: Fixed::ZERO,
    max: Fixed::ONE,
};
pub const FLOOR_RATIO_BOUNDS: Bounds = Bounds {
    min: Fixed::from_raw(500_000_000_000),
    max: Fixed::from_raw(1_500_000_000_000),
};
pub const MULTIPLIER_BOUNDS: Bounds = Bounds {
    min: Fixed::ONE,
    max: Fixed::from_int(3),
};
pub const EVENT_WEIGHT_BOUNDS: Bounds = Bounds {
    min: Fixed::ZERO,
    max: Fixed::from_int(10),
};
pub const MPOR_DAYS_MIN: u32 = 1;
pub const MPOR_DAYS_MAX: u32 = 10;

const HOUR_NS: u64 = 3_600 * 1_000_000_000;
pub const TIMELOCK_DURATION_MIN_NS: u64 = 24 * HOUR_NS;
/// Seven days: a compromised or departing risk administrator can delay the appointment of a
/// replacement by at most this long.
pub const TIMELOCK_DURATION_MAX_NS: u64 = 7 * 24 * HOUR_NS;
pub const DEFAULT_TIMELOCK_DURATION_NS: u64 = 48 * HOUR_NS;

/// Maximum length of an underlying identifier.
pub const MAX_UNDERLYING_LEN: usize = 16;

const MINUTE_NS: u64 = 60 * 1_000_000_000;

/// The Exchange Rate Canister on mainnet, `uf6dk-hyaaa-aaaaq-qaaaq-cai`.
pub const XRC_CANISTER_ID: Principal = Principal::from_slice(&[0, 0, 0, 0, 2, 16, 0, 1, 1, 1]);
/// Cycles attached to every Exchange Rate Canister request. It charges at most 500M (260M for a
/// crypto asset against USD, 20M from its cache) and refunds the rest.
pub const XRC_REQUEST_CYCLES: u128 = 1_000_000_000;
pub const DEFAULT_XRC_INDEX_INTERVAL_NS: u64 = 5 * MINUTE_NS;
/// How far ahead of the canister's clock a rate's timestamp may be. Further ahead, it could hold
/// back every later rate, which must be newer, until the clock catches up.
pub const XRC_MAX_CLOCK_SKEW_NS: u64 = MINUTE_NS;
pub const XRC_INDEX_INTERVAL_MIN_NS: u64 = MINUTE_NS;
pub const XRC_INDEX_INTERVAL_MAX_NS: u64 = HOUR_NS;
/// Maximum length of a symbol at the Exchange Rate Canister.
pub const MAX_XRC_SYMBOL_LEN: usize = 16;
pub const MIN_SOURCES_MIN: u32 = 1;
pub const MIN_SOURCES_MAX: u32 = 16;
pub const JUMP_LIMIT_BOUNDS: Bounds = Bounds {
    min: Fixed::from_raw(10_000_000_000),
    max: Fixed::from_raw(500_000_000_000),
};
pub const STALE_AFTER_MIN_NS: u64 = 5 * MINUTE_NS;
pub const STALE_AFTER_MAX_NS: u64 = 24 * HOUR_NS;
/// IM multiplier while an index is stale (section 5.4), within [`MULTIPLIER_BOUNDS`].
pub const DEFAULT_STALE_MULTIPLIER: Fixed = Fixed::from_raw(1_500_000_000_000);
/// An index value observed within this window after 00:00 UTC closes the previous day in the
/// history, as the Coinbase daily candles of the crypto backfill do.
pub const DAILY_SAMPLE_WINDOW_NS: u64 = HOUR_NS;

/// The currency every index and every series priced by one is quoted in.
pub const USD: &str = "USD";
/// The year a forward's carry accrues over: 365 days, whatever the calendar year.
pub const YEAR_NS: u64 = 365 * 24 * HOUR_NS;
/// A money-market rate is an annual simple rate between -5% and 100%.
pub const MONEY_MARKET_RATE_MIN: Fixed = Fixed::from_raw(-50_000_000_000);
pub const MONEY_MARKET_RATE_MAX: Fixed = Fixed::ONE;
pub const MARK_BAND_BOUNDS: Bounds = Bounds {
    min: Fixed::from_raw(1_000_000_000),
    max: Fixed::from_raw(100_000_000_000),
};
pub const DEFAULT_MARK_BAND: Fixed = Fixed::from_raw(10_000_000_000);
pub const IV_BAND_BOUNDS: Bounds = Bounds {
    min: Fixed::from_raw(50_000_000_000),
    max: Fixed::ONE,
};
pub const DEFAULT_IV_BAND: Fixed = Fixed::from_raw(250_000_000_000);
/// In USD.
pub const IMPACT_NOTIONAL_BOUNDS: Bounds = Bounds {
    min: Fixed::from_int(100),
    max: Fixed::from_int(10_000_000),
};
pub const DEFAULT_IMPACT_NOTIONAL: Fixed = Fixed::from_int(10_000);
pub const BASIS_TIME_CONSTANT_MIN_NS: u64 = 5 * MINUTE_NS;
pub const BASIS_TIME_CONSTANT_MAX_NS: u64 = 24 * HOUR_NS;
pub const DEFAULT_BASIS_TIME_CONSTANT_NS: u64 = HOUR_NS;
/// The price move of a stress scenario, as a fraction of the price: 1% to 95%. Applied in both
/// directions, so it stays below 100%, where the down move would leave no price.
pub const STRESS_PRICE_MOVE_BOUNDS: Bounds = Bounds {
    min: Fixed::from_raw(10_000_000_000),
    max: Fixed::from_raw(950_000_000_000),
};
/// The relative rise of volatility a stress scenario carries: none to 300%.
pub const STRESS_VOLATILITY_SHOCK_BOUNDS: Bounds = Bounds {
    min: Fixed::ZERO,
    max: Fixed::from_int(3),
};
/// The share of a fee paid to the default fund: 5% to all of it.
pub const DEFAULT_FUND_FEE_SHARE_BOUNDS: Bounds = Bounds {
    min: Fixed::from_raw(50_000_000_000),
    max: Fixed::ONE,
};
/// The protocol tranche as a fraction of the default fund's target: 5% to 50%.
pub const PROTOCOL_TRANCHE_RATIO_BOUNDS: Bounds = Bounds {
    min: Fixed::from_raw(50_000_000_000),
    max: Fixed::from_raw(500_000_000_000),
};

/// Maintenance margin as a fraction of initial margin: 50% to all of it.
pub const MM_RATIO_BOUNDS: Bounds = Bounds {
    min: Fixed::from_raw(500_000_000_000),
    max: Fixed::ONE,
};
pub const HEARTBEAT_INTERVAL_MIN_NS: u64 = 10 * 1_000_000_000;
pub const HEARTBEAT_INTERVAL_MAX_NS: u64 = 10 * MINUTE_NS;
/// The liquidation fee, as a fraction of the notional closed: none to 5%.
pub const LIQUIDATION_FEE_BOUNDS: Bounds = Bounds {
    min: Fixed::ZERO,
    max: Fixed::from_raw(50_000_000_000),
};
/// How far from the mark a resting order may take a liquidation step: 0.1% to 10%.
pub const LIQUIDATION_SLIPPAGE_BOUNDS: Bounds = Bounds {
    min: Fixed::from_raw(1_000_000_000),
    max: Fixed::from_raw(100_000_000_000),
};
/// The discount to the mark at which the default fund takes a step over: none to 10%.
pub const LIQUIDATION_DISCOUNT_BOUNDS: Bounds = Bounds {
    min: Fixed::ZERO,
    max: Fixed::from_raw(100_000_000_000),
};
/// The share of a position one liquidation step closes: 5% to all of it.
pub const LIQUIDATION_STEP_BOUNDS: Bounds = Bounds {
    min: Fixed::from_raw(50_000_000_000),
    max: Fixed::ONE,
};
/// How far the mark moves in favour of the positions an auto-deleveraging reduces: none to 1%.
pub const ADL_PRICE_ADJUSTMENT_BOUNDS: Bounds = Bounds {
    min: Fixed::ZERO,
    max: Fixed::from_raw(10_000_000_000),
};

/// Parameters of one underlying.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct UnderlyingRiskParams {
    /// EWMA decay (section 6.1).
    pub lambda: Fixed,
    /// Volatility-time weight of Saturdays and Sundays (section 6.3).
    pub weekend_weight: Fixed,
    /// Volatility floor as a fraction of long-run volatility (section 6.2).
    pub floor_ratio: Fixed,
    /// Margin period of risk, in days.
    pub mpor_days: u32,
    /// Manual risk multiplier `k` (section 6.4).
    pub k: Fixed,
    /// Collateral asset priced by this underlying's index, if any.
    pub oracle_asset_id: Option<AssetId>,
}

impl Default for UnderlyingRiskParams {
    fn default() -> Self {
        Self {
            lambda: Fixed::from_raw(940_000_000_000),
            weekend_weight: Fixed::ONE,
            floor_ratio: Fixed::from_raw(750_000_000_000),
            mpor_days: 5,
            k: Fixed::ONE,
            oracle_asset_id: None,
        }
    }
}

impl UnderlyingRiskParams {
    /// Checks every parameter against its bounds.
    pub fn validate(&self) -> Result<(), RiskError> {
        LAMBDA_BOUNDS.check("lambda", self.lambda)?;
        WEEKEND_WEIGHT_BOUNDS.check("weekend_weight", self.weekend_weight)?;
        FLOOR_RATIO_BOUNDS.check("floor_ratio", self.floor_ratio)?;
        MULTIPLIER_BOUNDS.check("k", self.k)?;
        check_mpor_days(self.mpor_days)
    }
}

/// Parameters that apply to every underlying.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct GlobalRiskParams {
    /// Multiplier applied to every underlying (section 6.4).
    pub global_k: Fixed,
    /// Delay of timelocked changes.
    pub timelock_duration_ns: u64,
}

impl Default for GlobalRiskParams {
    fn default() -> Self {
        Self {
            global_k: Fixed::ONE,
            timelock_duration_ns: DEFAULT_TIMELOCK_DURATION_NS,
        }
    }
}

pub fn check_mpor_days(mpor_days: u32) -> Result<(), RiskError> {
    if !(MPOR_DAYS_MIN..=MPOR_DAYS_MAX).contains(&mpor_days) {
        return Err(RiskError::InvalidParameter {
            parameter: "mpor_days".to_owned(),
            reason: format!("must be between {MPOR_DAYS_MIN} and {MPOR_DAYS_MAX}"),
        });
    }
    Ok(())
}

pub fn check_timelock_duration(duration_ns: u64) -> Result<(), RiskError> {
    if !(TIMELOCK_DURATION_MIN_NS..=TIMELOCK_DURATION_MAX_NS).contains(&duration_ns) {
        return Err(RiskError::InvalidParameter {
            parameter: "timelock_duration_ns".to_owned(),
            reason: format!(
                "must be between {TIMELOCK_DURATION_MIN_NS} and {TIMELOCK_DURATION_MAX_NS} nanoseconds"
            ),
        });
    }
    Ok(())
}

/// Canonical form of an underlying identifier: trimmed, upper case, 1 to 16 characters among `A-Z`,
/// `0-9`, `/`, `-` and `_`.
pub fn canonical_underlying(raw: &str) -> Result<String, RiskError> {
    let canonical = raw.trim().to_ascii_uppercase();
    let valid = !canonical.is_empty()
        && canonical.len() <= MAX_UNDERLYING_LEN
        && canonical.bytes().all(|b| {
            b.is_ascii_uppercase() || b.is_ascii_digit() || matches!(b, b'/' | b'-' | b'_')
        });
    if valid {
        Ok(canonical)
    } else {
        Err(RiskError::InvalidUnderlying(raw.to_owned()))
    }
}

/// Canonical form of a currency code: trimmed, upper case, 1 to 16 characters among `A-Z` and
/// `0-9`. The base of a series priced by an index (`BTC` of `BTC/USD`) is one.
pub fn canonical_currency(raw: &str) -> Result<String, RiskError> {
    let canonical = raw.trim().to_ascii_uppercase();
    let valid = !canonical.is_empty()
        && canonical.len() <= MAX_UNDERLYING_LEN
        && canonical
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit());
    if valid {
        Ok(canonical)
    } else {
        Err(RiskError::InvalidParameter {
            parameter: "currency".to_owned(),
            reason: format!("must be 1 to {MAX_UNDERLYING_LEN} characters of A-Z and 0-9"),
        })
    }
}

pub fn check_money_market_rate(rate: Fixed) -> Result<(), RiskError> {
    if rate < MONEY_MARKET_RATE_MIN || rate > MONEY_MARKET_RATE_MAX {
        return Err(RiskError::InvalidParameter {
            parameter: "rate".to_owned(),
            reason: format!("must be between {MONEY_MARKET_RATE_MIN} and {MONEY_MARKET_RATE_MAX}"),
        });
    }
    Ok(())
}

pub fn check_basis_time_constant(time_constant_ns: u64) -> Result<(), RiskError> {
    if !(BASIS_TIME_CONSTANT_MIN_NS..=BASIS_TIME_CONSTANT_MAX_NS).contains(&time_constant_ns) {
        return Err(RiskError::InvalidParameter {
            parameter: "basis_time_constant_ns".to_owned(),
            reason: format!(
                "must be between {BASIS_TIME_CONSTANT_MIN_NS} and {BASIS_TIME_CONSTANT_MAX_NS} nanoseconds"
            ),
        });
    }
    Ok(())
}

impl From<FixedError> for RiskError {
    fn from(error: FixedError) -> Self {
        Self::ArithmeticError(error.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::{
        canonical_currency, canonical_underlying, check_basis_time_constant,
        check_money_market_rate, check_mpor_days, check_timelock_duration, UnderlyingRiskParams,
        BASIS_TIME_CONSTANT_MAX_NS, BASIS_TIME_CONSTANT_MIN_NS, MONEY_MARKET_RATE_MAX,
        MONEY_MARKET_RATE_MIN, MULTIPLIER_BOUNDS, TIMELOCK_DURATION_MAX_NS,
        TIMELOCK_DURATION_MIN_NS,
    };
    use crate::{api::risk::errors::RiskError, risk::fixed::Fixed};

    #[test]
    fn defaults_are_within_bounds() {
        UnderlyingRiskParams::default().validate().unwrap();
    }

    #[test]
    fn multiplier_bounds_are_inclusive() {
        MULTIPLIER_BOUNDS.check("k", Fixed::ONE).unwrap();
        MULTIPLIER_BOUNDS.check("k", Fixed::from_int(3)).unwrap();
        assert!(matches!(
            MULTIPLIER_BOUNDS.check("k", Fixed::from_raw(999_999_999_999)),
            Err(RiskError::OutOfBounds { .. })
        ));
        assert!(matches!(
            MULTIPLIER_BOUNDS.check("k", Fixed::from_raw(3_000_000_000_001)),
            Err(RiskError::OutOfBounds { .. })
        ));
    }

    #[test]
    fn every_parameter_is_bounded() {
        let mut params = UnderlyingRiskParams {
            lambda: Fixed::from_raw(999_000_000_000),
            ..UnderlyingRiskParams::default()
        };
        assert!(params.validate().is_err());
        params = UnderlyingRiskParams {
            weekend_weight: Fixed::from_raw(1_000_000_000_001),
            ..UnderlyingRiskParams::default()
        };
        assert!(params.validate().is_err());
        params = UnderlyingRiskParams {
            floor_ratio: Fixed::from_raw(400_000_000_000),
            ..UnderlyingRiskParams::default()
        };
        assert!(params.validate().is_err());
        assert!(check_mpor_days(0).is_err());
        assert!(check_mpor_days(11).is_err());
        check_mpor_days(10).unwrap();
        check_timelock_duration(TIMELOCK_DURATION_MIN_NS).unwrap();
        check_timelock_duration(TIMELOCK_DURATION_MAX_NS).unwrap();
        assert!(check_timelock_duration(TIMELOCK_DURATION_MIN_NS - 1).is_err());
        assert!(check_timelock_duration(TIMELOCK_DURATION_MAX_NS + 1).is_err());
    }

    #[test]
    fn currencies_are_canonicalized_and_rates_bounded() {
        assert_eq!(canonical_currency(" usd ").unwrap(), "USD");
        assert_eq!(canonical_currency("USDC").unwrap(), "USDC");
        for raw in ["", "EUR/USD", "US D", "ABCDEFGHIJKLMNOPQ"] {
            assert!(canonical_currency(raw).is_err(), "{raw}");
        }
        check_money_market_rate(MONEY_MARKET_RATE_MIN).unwrap();
        check_money_market_rate(MONEY_MARKET_RATE_MAX).unwrap();
        assert!(check_money_market_rate(Fixed::from_raw(-50_000_000_001)).is_err());
        assert!(check_money_market_rate(Fixed::from_raw(1_000_000_000_001)).is_err());
        check_basis_time_constant(BASIS_TIME_CONSTANT_MIN_NS).unwrap();
        check_basis_time_constant(BASIS_TIME_CONSTANT_MAX_NS).unwrap();
        assert!(check_basis_time_constant(BASIS_TIME_CONSTANT_MIN_NS - 1).is_err());
        assert!(check_basis_time_constant(BASIS_TIME_CONSTANT_MAX_NS + 1).is_err());
    }

    #[test]
    fn underlyings_are_canonicalized() {
        assert_eq!(canonical_underlying(" btc ").unwrap(), "BTC");
        assert_eq!(canonical_underlying("eur/usd").unwrap(), "EUR/USD");
        assert!(canonical_underlying("").is_err());
        assert!(canonical_underlying("BTC USD").is_err());
        assert!(canonical_underlying("ABCDEFGHIJKLMNOPQ").is_err());
    }
}
