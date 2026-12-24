use std::collections::BTreeMap;

use candid::CandidType;
use serde::{Deserialize, Serialize};
use shared::types::{
    AssetId, AssetMetrics, BalanceDomain, CollateralAssetConfig, OutcomeId, SeriesId,
};

use crate::{
    types::{errors::AmountOverflow, user::User},
    utils::amounts::{add_signed, collateral_value, signed, sub_signed},
};

/// A composite key used to look up a position in a map.
pub type PositionKey = (User, SeriesId, Option<OutcomeId>);

/// A type alias for the map containing all user positions.
pub type PositionsMap = BTreeMap<PositionKey, Position>;

/// Represents an open position in a derivative series for a specific user.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct Position {
    /// The user who owns the position.
    pub user: User,
    /// The unique identifier of the derivative series.
    pub series_id: SeriesId,
    /// The specific outcome for categorical markets.
    pub outcome_id: Option<OutcomeId>,
    /// The net quantity of the position (positive for Long, negative for Short).
    pub net_qty: i128,
    /// The amount of margin reserved for this specific position in USD.
    pub reserved_margin_usd: u128,
}

/// Represents a user's account state in the clearing system.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct AccountState {
    /// The owner of the account.
    pub user: User,
    /// Real deposited collateral assets and their balances, scoped by domain.
    pub balances: BTreeMap<BalanceDomain, BTreeMap<AssetId, u128>>,
    /// Internal realised `PnL` / debt / credits, scoped by domain.
    pub cash_balances_usd: BTreeMap<BalanceDomain, i128>,
    /// The total required margin reserved for current activity, scoped by domain.
    pub reserved_margins_usd: BTreeMap<BalanceDomain, u128>,
}

/// The configuration and the metrics of an asset that counts as collateral: listed, enabled and
/// with a price. `None` for any other, which is worth nothing.
#[must_use]
pub fn priced_collateral<'a>(
    asset_id: &AssetId,
    configs: &'a BTreeMap<AssetId, CollateralAssetConfig>,
    metrics: &'a BTreeMap<AssetId, AssetMetrics>,
) -> Option<(&'a CollateralAssetConfig, &'a AssetMetrics)> {
    configs
        .get(asset_id)
        .filter(|config| config.is_enabled)
        .zip(metrics.get(asset_id))
}

impl AccountState {
    #[must_use]
    pub fn new(user: User) -> Self {
        Self {
            user,
            balances: BTreeMap::new(),
            cash_balances_usd: BTreeMap::new(),
            reserved_margins_usd: BTreeMap::new(),
        }
    }

    /// Retrieves the balance for a specific asset in a given domain.
    #[must_use]
    pub fn get_balance(&self, domain: BalanceDomain, asset_id: &AssetId) -> u128 {
        self.balances
            .get(&domain)
            .and_then(|m| m.get(asset_id))
            .copied()
            .unwrap_or(0)
    }

    /// Updates the balance for a specific asset in a given domain.
    pub fn set_balance(&mut self, domain: BalanceDomain, asset_id: AssetId, amount: u128) {
        if amount == 0 {
            if let Some(m) = self.balances.get_mut(&domain) {
                m.remove(&asset_id);
                if m.is_empty() {
                    self.balances.remove(&domain);
                }
            }
        } else {
            self.balances
                .entry(domain)
                .or_default()
                .insert(asset_id, amount);
        }
    }

    #[must_use]
    pub fn get_cash_balance_usd(&self, domain: BalanceDomain) -> i128 {
        *self.cash_balances_usd.get(&domain).unwrap_or(&0)
    }

    pub fn set_cash_balance_usd(&mut self, domain: BalanceDomain, amount: i128) {
        if amount == 0 {
            self.cash_balances_usd.remove(&domain);
        } else {
            self.cash_balances_usd.insert(domain, amount);
        }
    }

    #[must_use]
    pub fn get_reserved_margin_usd(&self, domain: BalanceDomain) -> u128 {
        *self.reserved_margins_usd.get(&domain).unwrap_or(&0)
    }

    pub fn set_reserved_margin_usd(&mut self, domain: BalanceDomain, amount: u128) {
        if amount == 0 {
            self.reserved_margins_usd.remove(&domain);
        } else {
            self.reserved_margins_usd.insert(domain, amount);
        }
    }

    /// Calculates the total account equity in USD using provided asset valuations for a specific
    /// domain: cash plus each enabled collateral asset at its price, after its haircut
    /// ([`collateral_value`]), floored at zero.
    ///
    /// # Errors
    /// [`AmountOverflow`] when a value or the total does not fit.
    pub fn calculate_equity_usd(
        &self,
        domain: BalanceDomain,
        configs: &BTreeMap<AssetId, CollateralAssetConfig>,
        metrics: &BTreeMap<AssetId, AssetMetrics>,
    ) -> Result<u128, AmountOverflow> {
        let raw = self.calculate_raw_equity_i128(domain, configs, metrics)?;
        Ok(raw.max(0).unsigned_abs())
    }

    /// Returns the raw (unclamped, signed) equity for a specific domain.
    ///
    /// Use this when you need to simulate post-settlement equity by adding a
    /// cashflow before applying the `max(0, ...)` floor.
    ///
    /// # Errors
    /// [`AmountOverflow`] when a value or the total does not fit.
    pub fn calculate_raw_equity_i128(
        &self,
        domain: BalanceDomain,
        configs: &BTreeMap<AssetId, CollateralAssetConfig>,
        metrics: &BTreeMap<AssetId, AssetMetrics>,
    ) -> Result<i128, AmountOverflow> {
        let Some(domain_balances) = self.balances.get(&domain) else {
            return Ok(self.get_cash_balance_usd(domain));
        };

        domain_balances.iter().try_fold(
            self.get_cash_balance_usd(domain),
            |equity, (asset_id, balance)| {
                let Some((config, metric)) = priced_collateral(asset_id, configs, metrics) else {
                    return Ok(equity);
                };
                add_signed(
                    equity,
                    signed(collateral_value(*balance, config, metric)?.usd)?,
                )
            },
        )
    }

    /// Calculates the available equity (excess margin) in USD for a specific domain.
    ///
    /// # Errors
    /// [`AmountOverflow`] when the equity or the difference does not fit.
    pub fn get_available_margin_usd(
        &self,
        domain: BalanceDomain,
        configs: &BTreeMap<AssetId, CollateralAssetConfig>,
        metrics: &BTreeMap<AssetId, AssetMetrics>,
    ) -> Result<i128, AmountOverflow> {
        sub_signed(
            signed(self.calculate_equity_usd(domain, configs, metrics)?)?,
            signed(self.get_reserved_margin_usd(domain))?,
        )
    }
}
