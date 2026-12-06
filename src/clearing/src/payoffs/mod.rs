pub(crate) mod fees;
pub(crate) mod types;
pub(crate) mod utils;

use core::cmp::Ordering;

use candid::CandidType;
use serde::{Deserialize, Serialize};
use shared::{
    constants::USD_DECIMALS,
    types::{BalanceDomain, OutcomeId, PayoffType, Price, Series, SettlementInput},
};
pub(crate) use types::RoundingMode;
use utils::checked_scale_price;
pub(crate) use utils::scale_price;

use crate::types::margin::Position;

#[derive(CandidType, Serialize, Deserialize, Clone, Debug, PartialEq)]
pub enum PayoffError {
    /// Provided settlement input does not match the series payoff type (e.g., Price for
    /// Categorical).
    InvalidSettlementType,
    /// Required strike price is missing for the series type.
    MissingStrike,
    /// Required settlement cap is missing for a `Linear` series.
    MissingSettlementCap,
    /// Outcome ID not provided for a categorical market.
    MissingOutcomeId,
    /// Internal math error (overflow/underflow).
    MathError(String),
}

/// Calculates the absolute payoff of the underlying per unit of quantity.
///
/// Returns the value (in USD base units) for a LONG position of 1 unit.
///
/// # Arguments
/// * `series` - The derivative series details.
/// * `outcome_id` - The specific outcome (for categorical markets).
/// * `settlement` - The settlement data (Price or `OutcomeId`).
pub fn get_unit_payoff(
    series: &Series,
    outcome_id: &Option<OutcomeId>,
    settlement: &SettlementInput,
) -> Result<u128, PayoffError> {
    if series.balance_domain == BalanceDomain::Social {
        return Ok(0);
    }

    let asset_decimals = u32::from(USD_DECIMALS);

    match series.payoff_type {
        PayoffType::Binary | PayoffType::Call | PayoffType::Put => {
            let SettlementInput::Price(settlement_price) = settlement else {
                return Err(PayoffError::InvalidSettlementType);
            };

            let source_precision = u32::from(settlement_price.decimals());
            let price_value = settlement_price.value();

            match series.payoff_type {
                PayoffType::Binary => {
                    // Binary Payoff: the per-unit LONG payout is the resolved
                    // price, between 0 and 1 unit. Floor for system safety
                    // (never pay out more than 1 unit due to rounding), and
                    // clamp to 1 unit: the short's payout is derived as
                    // `1 - unit` in `get_settlement_value`, which saturates at
                    // zero, so an oracle price above 1 would otherwise pay the
                    // long more than the two legs reserved between them.
                    let unit = 10_u128.pow(asset_decimals);
                    Ok(scale_price(
                        price_value,
                        asset_decimals,
                        source_precision,
                        RoundingMode::Floor,
                    )
                    .min(unit))
                }

                PayoffType::Call => {
                    // Vanilla Call: max(S - K, 0)
                    let strike_price_value = series
                        .strike
                        .as_ref()
                        .map(|p| {
                            scale_price(
                                p.value(),
                                source_precision,
                                u32::from(p.decimals()),
                                RoundingMode::Floor,
                            )
                        })
                        .ok_or(PayoffError::MissingStrike)?;

                    let raw_payoff = settlement_price.value().saturating_sub(strike_price_value);

                    Ok(scale_price(
                        raw_payoff,
                        asset_decimals,
                        source_precision,
                        RoundingMode::Floor,
                    ))
                }

                PayoffType::Put => {
                    // Vanilla Put: max(K - S, 0)
                    let strike_price_value = series
                        .strike
                        .as_ref()
                        .map(|p| {
                            scale_price(
                                p.value(),
                                source_precision,
                                u32::from(p.decimals()),
                                RoundingMode::Floor,
                            )
                        })
                        .ok_or(PayoffError::MissingStrike)?;

                    let raw_payoff = strike_price_value.saturating_sub(settlement_price.value());

                    Ok(scale_price(
                        raw_payoff,
                        asset_decimals,
                        source_precision,
                        RoundingMode::Floor,
                    ))
                }

                #[expect(
                    clippy::unreachable,
                    reason = "baseline of the quality gate: return an error instead, see docs/ai/patterns.md"
                )]
                PayoffType::Categorical | PayoffType::Linear => unreachable!(),
            }
        }

        PayoffType::Categorical => {
            let SettlementInput::Outcome(resolved_id) = settlement else {
                return Err(PayoffError::InvalidSettlementType);
            };

            let unit_payoff = 10_u128.pow(asset_decimals);

            match outcome_id {
                Some(id) if id == resolved_id => Ok(unit_payoff),
                _ => Ok(0),
            }
        }

        PayoffType::Linear => {
            // Linear (forward/NDF/future): the per-unit LONG gross payout is the
            // fixing `S_T`, clamped to `[0, cap]`. The short's gross payout is
            // derived as `cap - unit` in `get_settlement_value`, so clamping here
            // guarantees long + short net to zero even if the oracle prints
            // outside the band. Floor for system safety (never overpay).
            let SettlementInput::Price(settlement_price) = settlement else {
                return Err(PayoffError::InvalidSettlementType);
            };
            let cap = series
                .settlement_cap
                .as_ref()
                .ok_or(PayoffError::MissingSettlementCap)?;

            let settle_scaled = scale_price(
                settlement_price.value(),
                asset_decimals,
                u32::from(settlement_price.decimals()),
                RoundingMode::Floor,
            );
            let cap_scaled = scale_price(
                cap.value(),
                asset_decimals,
                u32::from(cap.decimals()),
                RoundingMode::Floor,
            );

            Ok(settle_scaled.min(cap_scaled))
        }
    }
}

/// Calculates the value of a position at settlement, in USD base units: what the account receives
/// when it is positive, what it pays when it is negative.
///
/// For Binary/Categorical products (Full Collateral model):
/// - Long: Payout = Qty * `UnitPayoff` (where `UnitPayoff` is 0 or 1)
/// - Short: Payout = Qty * (1.0 - `UnitPayoff`)
///
/// Total System Payout (Long + Short) always equals 1 unit of collateral. `Linear` splits its cap
/// the same way. These three are never negative: the loss of a leg is the part of its reserved
/// margin that does not come back.
///
/// For `Call` and `Put` the long receives `Qty * UnitPayoff` and the short pays the same amount,
/// so the two legs of a contract sum to zero. An option reserves nothing per position
/// ([`get_required_margin`]), so the value is the whole cashflow.
pub fn get_settlement_value(
    series: &Series,
    position: &Position,
    settlement: &SettlementInput,
) -> Result<i128, PayoffError> {
    // A Social series moves no cash on either leg. `get_unit_payoff` already
    // returns zero for it, but the short's payout below is `1 - unit`, which
    // would turn that zero into a full unit for every short contract.
    if series.balance_domain == BalanceDomain::Social {
        return Ok(0);
    }

    let qty = position.net_qty;
    let abs_qty = qty.unsigned_abs();
    let asset_decimals = u32::from(USD_DECIMALS);
    let max_payoff = 10_u128.pow(asset_decimals);

    let unit_payoff = get_unit_payoff(series, &position.outcome_id, settlement)?;

    let payout = match series.payoff_type {
        PayoffType::Binary | PayoffType::Categorical => {
            // Full Collateral Payoff Relationship:
            // Long + Short = 1.0 unit.
            // This zero-sum relationship is the bedrock of system solvency.
            if qty >= 0 {
                abs_qty * unit_payoff
            } else {
                // Short on losing outcome: receives their 1 unit collateral back (1 - 0 = 1).
                // Short on winning outcome: pays out their 1 unit (1 - 1 = 0).
                abs_qty * max_payoff.saturating_sub(unit_payoff)
            }
        }
        PayoffType::Linear => {
            // Linear zero-sum split, identical in shape to Binary/Categorical
            // but bounded by the per-series `cap` instead of 1.0 unit:
            //   long  gross payout = |qty| · S*
            //   short gross payout = |qty| · (cap − S*)
            // `unit_payoff` is `S*` (already clamped to [0, cap]). The signed PnL
            // is realised downstream as `payout − reserved_margin` in
            // `api/settlement/api.rs`.
            let cap = series
                .settlement_cap
                .as_ref()
                .ok_or(PayoffError::MissingSettlementCap)?;
            let cap_scaled = scale_price(
                cap.value(),
                asset_decimals,
                u32::from(cap.decimals()),
                RoundingMode::Floor,
            );

            if qty >= 0 {
                abs_qty * unit_payoff
            } else {
                abs_qty * cap_scaled.saturating_sub(unit_payoff)
            }
        }
        PayoffType::Call | PayoffType::Put => {
            let amount = abs_qty
                .checked_mul(unit_payoff)
                .and_then(|amount| i128::try_from(amount).ok())
                .ok_or_else(|| PayoffError::MathError("option settlement value".to_owned()))?;
            return Ok(if qty >= 0 { amount } else { -amount });
        }
    };

    i128::try_from(payout).map_err(|_| PayoffError::MathError("settlement value".to_owned()))
}

/// The premium of a trade of `qty` contracts at `price`, in USD base units: what the buyer of a
/// `Call` or a `Put` pays the seller when the trade executes (`docs/risk/margin-model.md`,
/// section 10.2). Zero for every other payoff, and for a Social series, which moves no cash.
///
/// The price is rounded up to `USD_DECIMALS`, and this one figure is what the buyer pays, what
/// the seller receives and what a resting buy order reserves ([`get_order_reserve`]).
pub fn get_trade_premium(series: &Series, price: &Price, qty: i128) -> Result<u128, PayoffError> {
    if series.balance_domain == BalanceDomain::Social
        || !matches!(series.payoff_type, PayoffType::Call | PayoffType::Put)
    {
        return Ok(0);
    }

    checked_scale_price(
        price.value(),
        u32::from(USD_DECIMALS),
        u32::from(price.decimals()),
        RoundingMode::Ceil,
    )
    .and_then(|price_usd| qty.unsigned_abs().checked_mul(price_usd))
    .filter(|premium| i128::try_from(*premium).is_ok())
    .ok_or_else(|| PayoffError::MathError("option premium".to_owned()))
}

/// What a resting order of `qty` contracts at `price` blocks until it fills or is cancelled
/// (`qty` positive for a buy, negative for a sell): the margin of the position it would open
/// ([`get_required_margin`]), plus, for a buy, the premium it will pay ([`get_trade_premium`]).
pub fn get_order_reserve(
    series: &Series,
    price: &Price,
    qty: i128,
    outcome_id: &Option<OutcomeId>,
) -> Result<u128, PayoffError> {
    let margin = get_required_margin(series, price, qty, outcome_id)?;
    if qty <= 0 {
        return Ok(margin);
    }
    margin
        .checked_add(get_trade_premium(series, price, qty)?)
        .ok_or_else(|| PayoffError::MathError("order reserve".to_owned()))
}

/// Calculates the required collateral (margin) to hold a position.
///
/// This represents the maximum potential loss for a position given the trade price. `Call` and
/// `Put` positions reserve nothing here.
///
/// For Binary/Categorical products (Full Collateral model):
/// - Long: Margin = Qty * Price
/// - Short: Margin = Qty * (1.0 - Price)
///
/// Total System Margin (Long + Short) always equals 1 unit per contract.
pub fn get_required_margin(
    series: &Series,
    price: &Price,
    qty: i128,
    _outcome_id: &Option<OutcomeId>,
) -> Result<u128, PayoffError> {
    if series.balance_domain == BalanceDomain::Social {
        return Ok(0);
    }

    let abs_qty = qty.unsigned_abs();
    let asset_decimals = u32::from(USD_DECIMALS);

    match series.payoff_type {
        PayoffType::Binary => {
            let source_precision = u32::from(price.decimals());
            let price_value = price.value();
            // We use Ceil for margin to ensure the user always has SLIGHTLY MORE
            // than required, protecting the system against micro-insolvencies
            // from precision loss.
            let scaled_price = scale_price(
                price_value,
                asset_decimals,
                source_precision,
                RoundingMode::Ceil,
            );
            let max_payoff = 10_u128.pow(asset_decimals);

            match qty.cmp(&0) {
                Ordering::Greater => Ok(abs_qty * scaled_price),
                Ordering::Less => Ok(abs_qty * (max_payoff.saturating_sub(scaled_price))),
                Ordering::Equal => Ok(0),
            }
        }

        // An option reserves nothing per position. The long is paid for in full when it trades
        // (`get_trade_premium`), so it can owe nothing more. The short is margined on the whole
        // account by the risk engine (`docs/risk/margin-model.md`, section 10.1), and no short
        // can grow until that engine runs (`check_short_option`).
        PayoffType::Call | PayoffType::Put => Ok(0),

        PayoffType::Categorical => {
            let unit_payoff = 10_u128.pow(asset_decimals);
            let source_precision = u32::from(price.decimals());
            let price_value = price.value();
            let scaled_price = scale_price(
                price_value,
                asset_decimals,
                source_precision,
                RoundingMode::Ceil,
            );

            match qty.cmp(&0) {
                Ordering::Greater => Ok(abs_qty * scaled_price),
                Ordering::Less => Ok(abs_qty * unit_payoff.saturating_sub(scaled_price)),
                Ordering::Equal => Ok(0),
            }
        }

        PayoffType::Linear => {
            // Band-bounded max loss, using the trade `price` as the agreed
            // forward rate F (captured like an option premium):
            //   long  reserves |qty| · F         (loss floor at S_T = 0)
            //   short reserves |qty| · (cap − F)  (loss cap at S_T = cap)
            // Rounding must mirror settlement to stay exactly zero-sum: the
            // entry `F` is ceiled (both legs reference the same ceiled `F`, so
            // it cancels) and the `cap` is floored to match the settlement clamp
            // in `get_unit_payoff` (a ceiled cap here would leave rounding dust
            // between `payout` and `reserved_margin`).
            let source_precision = u32::from(price.decimals());
            let entry_scaled = scale_price(
                price.value(),
                asset_decimals,
                source_precision,
                RoundingMode::Ceil,
            );

            match qty.cmp(&0) {
                Ordering::Greater => Ok(abs_qty * entry_scaled),
                Ordering::Less => {
                    let cap = series
                        .settlement_cap
                        .as_ref()
                        .ok_or(PayoffError::MissingSettlementCap)?;
                    let cap_scaled = scale_price(
                        cap.value(),
                        asset_decimals,
                        u32::from(cap.decimals()),
                        RoundingMode::Floor,
                    );
                    Ok(abs_qty * cap_scaled.saturating_sub(entry_scaled))
                }
                Ordering::Equal => Ok(0),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use candid::Principal;
    use shared::types::{
        BalanceDomain, Description, OutcomeId, PayoffType, PayoutUnit, Price, Resolution, Series,
        SeriesId, SettlementInput,
    };

    use crate::{
        payoffs::{
            get_order_reserve, get_required_margin, get_settlement_value, get_trade_premium,
            get_unit_payoff, PayoffError,
        },
        types::margin::Position,
    };

    fn mock_series(
        payoff_type: PayoffType,
        strike: Option<Price>,
        precision: u8,
        payout_unit: PayoutUnit,
    ) -> Series {
        Series {
            resolution: Resolution::new("Resolved per oracle at expiry"),
            series_id: SeriesId::from("test".to_owned()),
            underlying: "ICP".to_owned(),
            expiry_ns: 0,
            start_ns: None,
            payoff_type,
            strike,
            settlement_cap: None,
            price_precision: precision,
            payout_unit,
            oracle_source: "oracle".to_owned(),
            creator: Principal::anonymous(),
            created_at_ns: 1_000_000_000,
            title: "Test".to_owned(),
            description: Description::plain("Test Description"),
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

    #[test]
    fn binary_payoff_usd() {
        let series = mock_series(PayoffType::Binary, None, 8, PayoutUnit::usd());
        let price = Price::new(60_000_000, 8);
        let settlement = SettlementInput::Price(price);

        let pos_long = Position {
            user: Principal::anonymous().into(),
            series_id: series.series_id.clone(),
            outcome_id: None,
            net_qty: 10,
            reserved_margin_usd: 0,
        };
        let pos_short = Position {
            user: Principal::anonymous().into(),
            series_id: series.series_id.clone(),
            outcome_id: None,
            net_qty: -10,
            reserved_margin_usd: 0,
        };

        // Price 0.60 (60M, 8 dp). Max 1.0 in USD base units (10^USD_DECIMALS).
        assert_eq!(
            get_settlement_value(&series, &pos_long, &settlement).unwrap(),
            60_000
        );
        assert_eq!(
            get_settlement_value(&series, &pos_short, &settlement).unwrap(),
            40_000
        );
    }

    /// A Binary settlement price above one unit must not pay the long more
    /// than one unit: long plus short stays exactly one unit per contract,
    /// whatever the oracle submits.
    #[test]
    fn binary_settlement_clamps_above_one_unit() {
        let series = mock_series(PayoffType::Binary, None, 8, PayoutUnit::usd());
        let position = |net_qty: i128| Position {
            user: Principal::anonymous().into(),
            series_id: series.series_id.clone(),
            outcome_id: None,
            net_qty,
            reserved_margin_usd: 0,
        };

        for value in [100_000_001_u128, 200_000_000, 5_000_000_000] {
            let settlement = SettlementInput::Price(Price::new(value, 8));
            assert_eq!(
                get_unit_payoff(&series, &None, &settlement).unwrap(),
                10_000,
                "unit payoff for price {value}"
            );
            let long = get_settlement_value(&series, &position(10), &settlement).unwrap();
            let short = get_settlement_value(&series, &position(-10), &settlement).unwrap();
            assert_eq!(long, 100_000);
            assert_eq!(short, 0);
            assert_eq!(long + short, 10 * 10_000);
        }

        // Exactly one unit and anything below it are untouched.
        let at_one = SettlementInput::Price(Price::new(100_000_000, 8));
        assert_eq!(get_unit_payoff(&series, &None, &at_one).unwrap(), 10_000);
        let below = SettlementInput::Price(Price::new(99_990_000, 8));
        assert_eq!(get_unit_payoff(&series, &None, &below).unwrap(), 9_999);
    }

    #[test]
    fn call_payoff() {
        let strike_price = Price::new(100_0000_0000, 8); // $100.00
        let settle_price = Price::new(150_0000_0000, 8); // $150.00
        let settlement = SettlementInput::Price(settle_price);

        let series_usd = mock_series(
            PayoffType::Call,
            Some(strike_price.clone()),
            8,
            PayoutUnit::usd(),
        );
        let pos = Position {
            user: Principal::anonymous().into(),
            series_id: series_usd.series_id.clone(),
            outcome_id: None,
            net_qty: 1,
            reserved_margin_usd: 0,
        };
        // USD: (150 - 100) = 50.00 in 4-decimal units
        assert_eq!(
            get_settlement_value(&series_usd, &pos, &settlement).unwrap(),
            500_000
        );
    }

    #[test]
    fn put_payoff() {
        let strike_price = Price::new(100_0000_0000, 8); // $100.00
        let settle_price = Price::new(80_0000_0000, 8); // $80.00
        let settlement = SettlementInput::Price(settle_price);

        let series_usd = mock_series(
            PayoffType::Put,
            Some(strike_price.clone()),
            8,
            PayoutUnit::usd(),
        );
        let pos = Position {
            user: Principal::anonymous().into(),
            series_id: series_usd.series_id.clone(),
            outcome_id: None,
            net_qty: 1,
            reserved_margin_usd: 0,
        };
        // USD: (100 - 80) = 20.00 in 4-decimal units
        assert_eq!(
            get_settlement_value(&series_usd, &pos, &settlement).unwrap(),
            200_000
        );
    }

    fn option_position(series: &Series, net_qty: i128) -> Position {
        Position {
            user: Principal::anonymous().into(),
            series_id: series.series_id.clone(),
            outcome_id: None,
            net_qty,
            reserved_margin_usd: 0,
        }
    }

    /// Both sides of every option position at settlement: long and short, call and put, in, at
    /// and out of the money. The long receives the payoff, the short pays it, and the two legs
    /// of a contract sum to zero.
    #[test]
    fn option_settlement_pays_the_long_what_the_short_pays() {
        // Struck at $100.00.
        let strike = Price::new(100_0000_0000, 8);
        // (fixing in dollars, payoff of one call, payoff of one put), in USD base units.
        let fixings: [(u128, i128, i128); 5] = [
            (150, 500_000, 0),
            (101, 10_000, 0),
            (100, 0, 0),
            (99, 0, 10_000),
            (40, 0, 600_000),
        ];
        for (kind, pick) in [(PayoffType::Call, 0_usize), (PayoffType::Put, 1)] {
            let series = mock_series(kind, Some(strike.clone()), 8, PayoutUnit::usd());
            for (fixing, call_payoff, put_payoff) in fixings {
                let payoff = [call_payoff, put_payoff][pick];
                let settlement = SettlementInput::Price(Price::new(fixing * 1_0000_0000, 8));
                for qty in [1_i128, 7, 1_000] {
                    let long =
                        get_settlement_value(&series, &option_position(&series, qty), &settlement)
                            .unwrap();
                    let short =
                        get_settlement_value(&series, &option_position(&series, -qty), &settlement)
                            .unwrap();
                    assert_eq!(long, qty * payoff, "long, fixing {fixing}");
                    assert_eq!(short, -qty * payoff, "short, fixing {fixing}");
                    assert_eq!(long + short, 0);
                }
            }
            let flat = get_settlement_value(
                &series,
                &option_position(&series, 0),
                &SettlementInput::Price(Price::new(150_0000_0000, 8)),
            )
            .unwrap();
            assert_eq!(flat, 0);
        }
    }

    /// A fixing finer than `USD_DECIMALS` rounds the payoff down once, for both legs alike.
    #[test]
    fn option_settlement_rounds_both_legs_alike() {
        let series = mock_series(
            PayoffType::Call,
            Some(Price::new(100_0000_0000, 8)),
            8,
            PayoutUnit::usd(),
        );
        // $100.00019999 -> a payoff of 0.00019999, floored to 0.0001.
        let settlement = SettlementInput::Price(Price::new(100_0001_9999, 8));
        let long =
            get_settlement_value(&series, &option_position(&series, 3), &settlement).unwrap();
        let short =
            get_settlement_value(&series, &option_position(&series, -3), &settlement).unwrap();
        assert_eq!(long, 3);
        assert_eq!(short, -3);
    }

    #[test]
    fn option_settlement_of_a_social_series_moves_nothing() {
        let mut series = mock_series(
            PayoffType::Put,
            Some(Price::new(100_0000_0000, 8)),
            8,
            PayoutUnit::usd(),
        );
        series.balance_domain = BalanceDomain::Social;
        let settlement = SettlementInput::Price(Price::new(40_0000_0000, 8));
        for qty in [5, -5] {
            assert_eq!(
                get_settlement_value(&series, &option_position(&series, qty), &settlement).unwrap(),
                0
            );
        }
    }

    #[test]
    fn premium_is_the_price_rounded_up_times_the_quantity() {
        let strike = Some(Price::new(100_0000_0000, 8));
        for kind in [PayoffType::Call, PayoffType::Put] {
            let series = mock_series(kind, strike.clone(), 8, PayoutUnit::usd());
            // $5.25 a contract.
            let price = Price::new(5_2500_0000, 8);
            assert_eq!(get_trade_premium(&series, &price, 4).unwrap(), 210_000);
            // The sign of the quantity does not matter: it is one figure for both parties.
            assert_eq!(get_trade_premium(&series, &price, -4).unwrap(), 210_000);
            assert_eq!(get_trade_premium(&series, &price, 0).unwrap(), 0);
            // $0.00010001 rounds up to 0.0002.
            let fine = Price::new(1_0001, 8);
            assert_eq!(get_trade_premium(&series, &fine, 10).unwrap(), 20);
            // A price with fewer decimals than USD.
            assert_eq!(
                get_trade_premium(&series, &Price::new(7, 0), 2).unwrap(),
                140_000
            );
        }
    }

    #[test]
    fn premium_is_zero_where_no_premium_is_paid() {
        let price = Price::new(60_000_000, 8);
        for kind in [
            PayoffType::Binary,
            PayoffType::Categorical,
            PayoffType::Linear,
        ] {
            let series = mock_series(kind, None, 8, PayoutUnit::usd());
            assert_eq!(get_trade_premium(&series, &price, 10).unwrap(), 0);
        }
        let mut social = mock_series(
            PayoffType::Call,
            Some(Price::new(100_000_000, 8)),
            8,
            PayoutUnit::usd(),
        );
        social.balance_domain = BalanceDomain::Social;
        assert_eq!(get_trade_premium(&social, &price, 10).unwrap(), 0);
    }

    #[test]
    fn premium_overflow_is_an_error() {
        let series = mock_series(
            PayoffType::Call,
            Some(Price::new(100_000_000, 8)),
            8,
            PayoutUnit::usd(),
        );
        let price = Price::new(u128::MAX / 2, 8);
        assert!(matches!(
            get_trade_premium(&series, &price, i128::MAX),
            Err(PayoffError::MathError(_))
        ));
        // A price too large to scale to `USD_DECIMALS` is refused before any multiplication, for
        // one contract and for the reserve of an order alike.
        let oversized = Price::new(u128::MAX, 0);
        assert!(matches!(
            get_trade_premium(&series, &oversized, 1),
            Err(PayoffError::MathError(_))
        ));
        assert!(matches!(
            get_order_reserve(&series, &oversized, 1, &None),
            Err(PayoffError::MathError(_))
        ));
        // The largest price that fits still gives its premium.
        let largest = Price::new(u128::MAX / 100_000, 0);
        assert_eq!(
            get_trade_premium(&series, &largest, 1).unwrap(),
            (u128::MAX / 100_000) * 10_000
        );
    }

    /// A resting buy order of an option blocks the premium it will pay; a resting sell blocks
    /// nothing. The other payoffs block their margin, as before.
    #[test]
    fn order_reserve_is_the_margin_plus_the_premium_of_a_buy() {
        let price = Price::new(60_000_000, 8); // 0.60
        for kind in [PayoffType::Call, PayoffType::Put] {
            let series = mock_series(kind, Some(Price::new(100_000_000, 8)), 8, PayoutUnit::usd());
            assert_eq!(
                get_order_reserve(&series, &price, 10, &None).unwrap(),
                60_000
            );
            assert_eq!(get_order_reserve(&series, &price, -10, &None).unwrap(), 0);
        }
        let binary = mock_series(PayoffType::Binary, None, 8, PayoutUnit::usd());
        for qty in [10, -10] {
            assert_eq!(
                get_order_reserve(&binary, &price, qty, &None).unwrap(),
                get_required_margin(&binary, &price, qty, &None).unwrap()
            );
        }
    }

    #[test]
    fn margin_logic() {
        let price = Price::new(60_000_000, 8); // 0.60 (8 decimals)
        let series_usd = mock_series(PayoffType::Binary, None, 8, PayoutUnit::usd());
        // Long Binary: 0.60 -> 6_000 (4-decimal USD)
        assert_eq!(
            get_required_margin(&series_usd, &price, 1, &None).unwrap(),
            6_000
        );
        // Short Binary: (1.0 - 0.6) = 0.40 -> 4_000
        assert_eq!(
            get_required_margin(&series_usd, &price, -1, &None).unwrap(),
            4_000
        );

        // An option reserves nothing per position, long or short, at any price.
        let strike = Price::new(100_000_000, 8); // $1.00
        for payoff_type in [PayoffType::Call, PayoffType::Put] {
            let series = mock_series(payoff_type, Some(strike.clone()), 8, PayoutUnit::usd());
            for qty in [10, -10, 0] {
                for price in [&price, &strike, &Price::new(1, 8)] {
                    assert_eq!(get_required_margin(&series, price, qty, &None).unwrap(), 0);
                }
            }
        }
    }

    #[test]
    fn rounding_precision() {
        // USD: canonical `USD_DECIMALS`
        let series_usd = mock_series(PayoffType::Binary, None, 8, PayoutUnit::usd());

        // Use an unaligned price to verify proper rounding (conversion between 8 and 4 decimals).
        let unaligned_price = Price::new(35_555_555, 8);

        // Margin (Ceil): div_ceil(35_555_555, 10_000)
        assert_eq!(
            get_required_margin(&series_usd, &unaligned_price, 1, &None).unwrap(),
            3556
        );

        let settlement = SettlementInput::Price(unaligned_price);
        let pos = Position {
            user: Principal::anonymous().into(),
            series_id: series_usd.series_id.clone(),
            outcome_id: None,
            net_qty: 1,
            reserved_margin_usd: 0,
        };
        // Settlement (Floor): 35_555_555 / 10_000
        assert_eq!(
            get_settlement_value(&series_usd, &pos, &settlement).unwrap(),
            3555
        );
    }

    #[test]
    fn categorical_payoff() {
        let outcome_a = OutcomeId::from("A".to_owned());
        let outcome_b = OutcomeId::from("B".to_owned());
        let series = mock_series(PayoffType::Categorical, None, 8, PayoutUnit::usd());

        let pos_a = Position {
            user: Principal::anonymous().into(),
            series_id: series.series_id.clone(),
            outcome_id: Some(outcome_a.clone()),
            net_qty: 10,
            reserved_margin_usd: 0,
        };

        let settle_a = SettlementInput::Outcome(outcome_a.clone());
        let settle_b = SettlementInput::Outcome(outcome_b);

        // 10 units of A pays 10.0 USD if A wins
        assert_eq!(
            get_settlement_value(&series, &pos_a, &settle_a).unwrap(),
            100_000
        );
        // 10 units of A pays 0 if B wins
        assert_eq!(get_settlement_value(&series, &pos_a, &settle_b).unwrap(), 0);

        let pos_short_a = Position {
            user: Principal::anonymous().into(),
            series_id: series.series_id.clone(),
            outcome_id: Some(outcome_a),
            net_qty: -10,
            reserved_margin_usd: 0,
        };
        // Short A pays 0 if A wins
        assert_eq!(
            get_settlement_value(&series, &pos_short_a, &settle_a).unwrap(),
            0
        );
        // Short A pays 10.0 if B wins (collateral return)
        assert_eq!(
            get_settlement_value(&series, &pos_short_a, &settle_b).unwrap(),
            100_000
        );
    }

    #[test]
    fn categorical_margin() {
        let outcome_a = OutcomeId::from("A".to_owned());
        let series = mock_series(PayoffType::Categorical, None, 8, PayoutUnit::usd());
        let price = Price::new(40_000_000, 8); // $0.40

        // Long requires paying the price: 10 * 0.40 = 4.0 USD
        assert_eq!(
            get_required_margin(&series, &price, 10, &Some(outcome_a.clone())).unwrap(),
            40_000
        );
        // Short requires 1 - price: 10 * (1.0 - 0.40) = 6.0 USD
        assert_eq!(
            get_required_margin(&series, &price, -10, &Some(outcome_a)).unwrap(),
            60_000
        );
    }

    #[test]
    fn missing_strike() {
        let series = mock_series(PayoffType::Call, None, 8, PayoutUnit::usd());
        let settlement = SettlementInput::Price(Price::new(100, 8));
        let pos = Position {
            user: Principal::anonymous().into(),
            series_id: series.series_id.clone(),
            outcome_id: None,
            net_qty: 1,
            reserved_margin_usd: 0,
        };

        let result = get_settlement_value(&series, &pos, &settlement);
        assert_eq!(result.unwrap_err(), PayoffError::MissingStrike);
    }

    #[test]
    fn invalid_settlement_type() {
        let series = mock_series(PayoffType::Binary, None, 8, PayoutUnit::usd());
        let settlement = SettlementInput::Outcome(OutcomeId::from("A".to_owned()));
        let pos = Position {
            user: Principal::anonymous().into(),
            series_id: series.series_id.clone(),
            outcome_id: None,
            net_qty: 1,
            reserved_margin_usd: 0,
        };

        let result = get_settlement_value(&series, &pos, &settlement);
        assert_eq!(result.unwrap_err(), PayoffError::InvalidSettlementType);
    }

    // --- Linear (forward / NDF / future) ---

    /// A `Linear` USD series with the given settlement cap (8-decimal value).
    fn linear_series(cap_value_8dp: u128) -> Series {
        let mut s = mock_series(PayoffType::Linear, None, 8, PayoutUnit::usd());
        s.settlement_cap = Some(Price::new(cap_value_8dp, 8));
        s
    }

    fn linear_pos(series: &Series, net_qty: i128) -> Position {
        Position {
            user: Principal::anonymous().into(),
            series_id: series.series_id.clone(),
            outcome_id: None,
            net_qty,
            reserved_margin_usd: 0,
        }
    }

    #[test]
    fn linear_settlement_is_zero_sum() {
        // Forward on ICP: cap $20.00, agreed rate (trade price) $8.00, fixing $12.00.
        let series = linear_series(20_0000_0000);
        let entry = Price::new(8_0000_0000, 8);
        let settle = SettlementInput::Price(Price::new(12_0000_0000, 8));

        // per-unit long gross payout = clamp(S_T, 0, cap) = $12.00 -> 120_000 (4dp)
        assert_eq!(get_unit_payoff(&series, &None, &settle).unwrap(), 120_000);

        let long = linear_pos(&series, 10);
        let short = linear_pos(&series, -10);
        let payout_long = get_settlement_value(&series, &long, &settle).unwrap();
        let payout_short = get_settlement_value(&series, &short, &settle).unwrap();
        assert_eq!(payout_long, 1_200_000); // 10 * $12.00
        assert_eq!(payout_short, 800_000); // 10 * ($20 - $12)

        // Reserved margin uses the entry (forward) rate.
        let res_long = get_required_margin(&series, &entry, 10, &None).unwrap();
        let res_short = get_required_margin(&series, &entry, -10, &None).unwrap();
        assert_eq!(res_long, 800_000); // 10 * $8.00
        assert_eq!(res_short, 1_200_000); // 10 * ($20 - $8)

        // Signed PnL = gross payout - reserved margin (settlement-layer identity).
        let pnl_long = payout_long - res_long.cast_signed();
        let pnl_short = payout_short - res_short.cast_signed();
        assert_eq!(pnl_long, 400_000); // +$40 = 10 * ($12 - $8)
        assert_eq!(pnl_short, -400_000); // -$40
        assert_eq!(
            pnl_long + pnl_short,
            0,
            "long and short PnL must net to zero"
        );
    }

    #[test]
    fn linear_settlement_clamps_above_cap() {
        // Fixing $25.00 prints above the $20.00 cap: both legs settle at the cap,
        // so the system stays zero-sum (short loss bounded, long gain bounded).
        let series = linear_series(20_0000_0000);
        let entry = Price::new(8_0000_0000, 8);
        let settle = SettlementInput::Price(Price::new(25_0000_0000, 8));

        assert_eq!(get_unit_payoff(&series, &None, &settle).unwrap(), 200_000); // capped $20
        let long = linear_pos(&series, 10);
        let short = linear_pos(&series, -10);
        assert_eq!(
            get_settlement_value(&series, &long, &settle).unwrap(),
            2_000_000
        );
        assert_eq!(get_settlement_value(&series, &short, &settle).unwrap(), 0);

        let pnl_long = 2_000_000_i128
            - get_required_margin(&series, &entry, 10, &None)
                .unwrap()
                .cast_signed();
        let pnl_short = 0_i128
            - get_required_margin(&series, &entry, -10, &None)
                .unwrap()
                .cast_signed();
        assert_eq!(pnl_long + pnl_short, 0);
    }

    #[test]
    fn linear_zero_sum_with_cap_not_aligned_to_usd_decimals() {
        // Cap $20.000050 does not divide evenly into USD_DECIMALS (4dp): it
        // floors to 200_000 but ceils to 200_001. Margin and settlement must
        // both use the *floored* cap, else the short over-reserves by 1 base
        // unit and long+short PnL no longer nets to zero.
        let series = linear_series(20_0000_5000); // $20.00005000 (8dp)
        let entry = Price::new(5_0000_0000, 8); // $5.00
        let settle = SettlementInput::Price(Price::new(8_0000_0000, 8)); // $8.00

        let long = linear_pos(&series, 1);
        let short = linear_pos(&series, -1);

        let pnl_long = get_settlement_value(&series, &long, &settle).unwrap()
            - get_required_margin(&series, &entry, 1, &None)
                .unwrap()
                .cast_signed();
        let pnl_short = get_settlement_value(&series, &short, &settle).unwrap()
            - get_required_margin(&series, &entry, -1, &None)
                .unwrap()
                .cast_signed();

        assert_eq!(
            pnl_long + pnl_short,
            0,
            "unaligned cap must still net to zero (long {pnl_long}, short {pnl_short})"
        );
    }

    #[test]
    fn linear_margin_band() {
        let series = linear_series(20_0000_0000);
        let entry = Price::new(8_0000_0000, 8);
        assert_eq!(
            get_required_margin(&series, &entry, 5, &None).unwrap(),
            400_000
        ); // 5 * $8
        assert_eq!(
            get_required_margin(&series, &entry, -5, &None).unwrap(),
            600_000
        ); // 5 * ($20-$8)
        assert_eq!(get_required_margin(&series, &entry, 0, &None).unwrap(), 0);
    }

    #[test]
    fn linear_missing_cap_is_rejected() {
        // A `Linear` series without a cap cannot settle or margin its short leg.
        let series = mock_series(PayoffType::Linear, None, 8, PayoutUnit::usd());
        let entry = Price::new(8_0000_0000, 8);
        let settle = SettlementInput::Price(Price::new(12_0000_0000, 8));

        assert_eq!(
            get_unit_payoff(&series, &None, &settle).unwrap_err(),
            PayoffError::MissingSettlementCap
        );
        let long = linear_pos(&series, 10);
        assert_eq!(
            get_settlement_value(&series, &long, &settle).unwrap_err(),
            PayoffError::MissingSettlementCap
        );
        assert_eq!(
            get_required_margin(&series, &entry, -10, &None).unwrap_err(),
            PayoffError::MissingSettlementCap
        );
    }
}
