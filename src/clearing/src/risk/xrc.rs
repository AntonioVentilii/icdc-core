//! Feeds the price indices from the Exchange Rate Canister (`docs/risk/margin-model.md`, section
//! 9.5; phase 2 plan, section 2.1).
//!
//! One self-rescheduling timer asks the Exchange Rate Canister for `BASE/USD` of every underlying
//! with an index, every `xrc_index_interval`. The next round is scheduled before the current one
//! runs, so a failed or trapped call never stops the chain; overlapping rounds are harmless because
//! an index ignores a rate that is not later than the one it holds.

use core::time::Duration;

use candid::Principal;
use ic_cdk::call::Call;
use ic_cdk_timers::set_timer;
use ic_xrc_types::{
    Asset, AssetClass, ExchangeRate, GetExchangeRateRequest, GetExchangeRateResult,
};
use shared::types::DecimalValue;

use crate::{
    memory::{ASSET_METRICS, LIMIT_ORDERS, RISK_STATE, SERIES},
    risk::{
        fixed::Fixed,
        index::{IndexAttemptOutcome, IndexValue},
        params::{USD, XRC_MAX_CLOCK_SKEW_NS, XRC_REQUEST_CYCLES},
    },
    utils::system::{canister_id, now_ns},
};

const NS_PER_SECOND: u64 = 1_000_000_000;

fn request(symbol: &str) -> GetExchangeRateRequest {
    GetExchangeRateRequest {
        base_asset: Asset {
            symbol: symbol.to_owned(),
            class: AssetClass::Cryptocurrency,
        },
        quote_asset: Asset {
            symbol: USD.to_owned(),
            class: AssetClass::FiatCurrency,
        },
        timestamp: None,
    }
}

fn rejected(reason: impl Into<String>) -> IndexAttemptOutcome {
    IndexAttemptOutcome::Rejected(reason.into())
}

/// Turns an answer of the Exchange Rate Canister into an index value: the pair asked for, a
/// positive rate in its own decimals, a timestamp not ahead of the clock by more than the skew
/// allowed.
pub fn index_value_from(
    result: &GetExchangeRateResult,
    symbol: &str,
    now_ns: u64,
) -> Result<IndexValue, IndexAttemptOutcome> {
    let rate: &ExchangeRate = match result {
        GetExchangeRateResult::Ok(rate) => rate,
        GetExchangeRateResult::Err(error) => return Err(rejected(format!("{error:?}"))),
    };
    let pair_ok = rate.base_asset.symbol == symbol
        && rate.base_asset.class == AssetClass::Cryptocurrency
        && rate.quote_asset.symbol == USD
        && rate.quote_asset.class == AssetClass::FiatCurrency;
    if !pair_ok {
        return Err(rejected("answer for another pair"));
    }
    if rate.rate == 0 {
        return Err(rejected("zero rate"));
    }
    let decimals = u8::try_from(rate.metadata.decimals)
        .map_err(|_| rejected(format!("{} decimals", rate.metadata.decimals)))?;
    let price = Fixed::from_decimal(&DecimalValue::new(u128::from(rate.rate), decimals))
        .map_err(|e| rejected(e.to_string()))?;
    if price <= Fixed::ZERO {
        return Err(rejected(format!(
            "rate {} with {decimals} decimals is zero at 12 decimals",
            rate.rate
        )));
    }
    let observed_at_ns = rate
        .timestamp
        .checked_mul(NS_PER_SECOND)
        .filter(|t| *t <= now_ns.saturating_add(XRC_MAX_CLOCK_SKEW_NS))
        .ok_or_else(|| rejected(format!("timestamp {} in the future", rate.timestamp)))?;
    Ok(IndexValue {
        price,
        observed_at_ns,
        sources: u32::try_from(rate.metadata.base_asset_num_received_rates).unwrap_or(u32::MAX),
    })
}

async fn fetch(xrc: Principal, symbol: &str) -> Result<IndexValue, IndexAttemptOutcome> {
    let response = Call::bounded_wait(xrc, "get_exchange_rate")
        .with_arg(request(symbol))
        .with_cycles(XRC_REQUEST_CYCLES)
        .await
        .map_err(|e| IndexAttemptOutcome::CallFailed(e.to_string()))?;
    let result: GetExchangeRateResult = response
        .candid()
        .map_err(|e| rejected(format!("undecodable answer: {e}")))?;
    index_value_from(&result, symbol, now_ns())
}

/// Records a rate and, when the index moved, prices the collateral asset mapped to it.
fn apply(underlying: &str, source_generation: u64, rate: Result<IndexValue, IndexAttemptOutcome>) {
    let now = now_ns();
    let (accepted, asset) = RISK_STATE.with(|s| {
        let mut state = s.borrow_mut();
        let accepted =
            state.record_index_rate(underlying, source_generation, rate, canister_id(), now);
        (accepted, state.collateral_priced_by(underlying))
    });
    let (Some(value), Some(asset)) = (accepted, asset) else {
        return;
    };
    let Ok(price_usd) = value.price.to_decimal() else {
        return;
    };
    ASSET_METRICS.with(|m| {
        if let Some(metrics) = m.borrow_mut().get_mut(&asset) {
            metrics.price_usd = price_usd;
            metrics.last_updated_ns = Some(now);
        }
    });
}

/// Asks the Exchange Rate Canister for every index once. The timer runs it every interval, and
/// the heartbeat once more before it liquidates (`docs/risk/margin-model.md`, section 9.5).
pub(crate) async fn run_round() {
    let (xrc, sources) = RISK_STATE.with(|s| {
        let state = s.borrow();
        (state.price_state().xrc_canister, state.index_sources())
    });
    for (underlying, symbol, source_generation) in sources {
        let rate = fetch(xrc, &symbol).await;
        apply(&underlying, source_generation, rate);
    }
    update_basis_averages();
}

/// Moves the basis average of every `Linear` series towards what its book shows, on the forwards
/// this round's rates give (phase 3 plan, section 3.3).
fn update_basis_averages() {
    let now = now_ns();
    SERIES.with(|series| {
        LIMIT_ORDERS.with(|orders| {
            RISK_STATE.with(|state| {
                state.borrow_mut().update_basis_averages(
                    series.borrow().values(),
                    &orders.borrow(),
                    now,
                );
            });
        });
    });
}

/// Schedules the next index round after the current interval. Called from `init` and
/// `post_upgrade`, since timers do not survive an upgrade, and by every round for the next one.
pub(crate) fn start_index_timer() {
    let interval_ns = RISK_STATE.with(|s| s.borrow().price_state().xrc_index_interval_ns);
    set_timer(Duration::from_nanos(interval_ns), async {
        start_index_timer();
        run_round().await;
    });
}

#[cfg(test)]
mod tests {
    use ic_xrc_types::{
        Asset, AssetClass, ExchangeRate, ExchangeRateError, ExchangeRateMetadata,
        GetExchangeRateResult,
    };

    use super::index_value_from;
    use crate::risk::{
        fixed::Fixed,
        index::{IndexAttemptOutcome, IndexValue},
    };

    const NOW: u64 = 1_800_000_000 * 1_000_000_000;

    fn answer(symbol: &str, rate: u64, decimals: u32, timestamp: u64) -> GetExchangeRateResult {
        GetExchangeRateResult::Ok(ExchangeRate {
            base_asset: Asset {
                symbol: symbol.to_owned(),
                class: AssetClass::Cryptocurrency,
            },
            quote_asset: Asset {
                symbol: "USD".to_owned(),
                class: AssetClass::FiatCurrency,
            },
            timestamp,
            rate,
            metadata: ExchangeRateMetadata {
                decimals,
                base_asset_num_queried_sources: 9,
                base_asset_num_received_rates: 7,
                quote_asset_num_queried_sources: 0,
                quote_asset_num_received_rates: 0,
                standard_deviation: 0,
                forex_timestamp: None,
            },
        })
    }

    #[test]
    fn a_rate_becomes_an_index_value_in_twelve_decimals() {
        assert_eq!(
            index_value_from(
                &answer("BTC", 105_000_500_000_000, 9, 1_800_000_000),
                "BTC",
                NOW
            ),
            Ok(IndexValue {
                price: Fixed::from_raw(105_000_500_000_000_000),
                observed_at_ns: NOW,
                sources: 7,
            })
        );
    }

    #[test]
    fn unusable_answers_are_rejected() {
        let rejected = |r: Result<IndexValue, IndexAttemptOutcome>| {
            matches!(r, Err(IndexAttemptOutcome::Rejected(_)))
        };
        assert!(rejected(index_value_from(
            &answer("ETH", 1, 9, 1_800_000_000),
            "BTC",
            NOW
        )));
        assert!(rejected(index_value_from(
            &answer("BTC", 0, 9, 1_800_000_000),
            "BTC",
            NOW
        )));
        assert!(index_value_from(&answer("BTC", 1, 9, 1_800_000_060), "BTC", NOW).is_ok());
        assert!(rejected(index_value_from(
            &answer("BTC", 1, 9, 1_800_000_061),
            "BTC",
            NOW
        )));
        assert!(rejected(index_value_from(
            &answer("BTC", 1, 300, 1_800_000_000),
            "BTC",
            NOW
        )));
        assert!(
            rejected(index_value_from(
                &answer("BTC", 1, 13, 1_800_000_000),
                "BTC",
                NOW
            )),
            "a positive rate that truncates to zero"
        );
        assert!(rejected(index_value_from(
            &GetExchangeRateResult::Err(ExchangeRateError::CryptoBaseAssetNotFound),
            "BTC",
            NOW
        )));
    }
}
