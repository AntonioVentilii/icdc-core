use std::collections::BTreeMap;

use shared::types::{AssetId, AssetMetrics, BalanceDomain, CollateralAssetConfig};

use crate::{
    api::account::results::{AccountStateResponse, AssetWorth},
    types::{errors::AmountOverflow, margin::AccountState},
    utils::amounts::{collateral_value, CollateralValue},
};

pub struct AccountService;

impl AccountService {
    /// The account's state in `domain` with each collateral balance valued in USD
    /// ([`collateral_value`]); an asset that is not enabled or has no price is worth nothing.
    ///
    /// # Errors
    /// [`AmountOverflow`] when a value or the equity does not fit.
    pub fn build_account_state_response(
        state: AccountState,
        domain: BalanceDomain,
        configs: &BTreeMap<AssetId, CollateralAssetConfig>,
        metrics: &BTreeMap<AssetId, AssetMetrics>,
    ) -> Result<AccountStateResponse, AmountOverflow> {
        let assets = state
            .balances
            .get(&domain)
            .into_iter()
            .flatten()
            .map(|(asset_id, balance)| {
                let priced = configs
                    .get(asset_id)
                    .filter(|config| config.is_enabled)
                    .zip(metrics.get(asset_id));
                let (value, haircut_bps) = match priced {
                    Some((config, metric)) => (
                        collateral_value(*balance, config, metric)?,
                        metric.haircut_bps,
                    ),
                    None => (
                        CollateralValue {
                            usd: 0,
                            pre_haircut_usd: 0,
                        },
                        0,
                    ),
                };
                Ok(AssetWorth {
                    asset_id: asset_id.clone(),
                    balance: *balance,
                    value_usd: value.usd,
                    pre_haircut_value_usd: value.pre_haircut_usd,
                    haircut_bps,
                })
            })
            .collect::<Result<_, AmountOverflow>>()?;

        Ok(AccountStateResponse {
            total_equity_usd: state.calculate_equity_usd(domain, configs, metrics)?,
            available_margin_usd: state.get_available_margin_usd(domain, configs, metrics)?,
            assets,
            state,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use candid::Principal;
    use shared::types::{
        asset::Asset, decimal::DecimalValue, AssetId, AssetMetrics, BalanceDomain,
        CollateralAssetConfig,
    };

    /// Matches default collateral domain allowlists: core domains only (not app-specific).
    fn default_domain_allowlist() -> Vec<BalanceDomain> {
        vec![BalanceDomain::Settlement, BalanceDomain::Playground]
    }

    use crate::{
        account::service::AccountService,
        types::{margin::AccountState, user::User},
    };

    #[test]
    fn build_account_state_response_basic() {
        let mut state = AccountState::new(User::from(Principal::anonymous()));
        let asset_id = AssetId::from("ICP");
        state.set_balance(BalanceDomain::Settlement, asset_id.clone(), 100_000_000); // 1 ICP (8 decimals)

        let mut configs = BTreeMap::new();
        configs.insert(
            asset_id.clone(),
            CollateralAssetConfig {
                asset_id: asset_id.clone(),
                asset: Asset::Icrc(Principal::anonymous()),
                symbol: "ICP".to_owned(),
                decimals: 8,
                is_enabled: true,
                oracle_id: None,
                allowed_balance_domains: default_domain_allowlist(),
            },
        );

        let mut metrics = BTreeMap::new();
        metrics.insert(
            asset_id.clone(),
            AssetMetrics {
                price_usd: DecimalValue {
                    value: 10_000_000,
                    decimals: 6,
                }, // $10
                haircut_bps: 1000, // 10% haircut
                latest_transfer_fee: None,
                insurance_fee_ratio: None,
                protocol_fee_ratio: None,
                last_updated_ns: None,
            },
        );

        let response = AccountService::build_account_state_response(
            state,
            BalanceDomain::Settlement,
            &configs,
            &metrics,
        )
        .unwrap();

        assert_eq!(response.assets.len(), 1);
        let worth = &response.assets[0];
        assert_eq!(worth.asset_id, "ICP");
        assert_eq!(worth.balance, 100_000_000);
        assert_eq!(worth.pre_haircut_value_usd, 100_000); // $10
        assert_eq!(worth.value_usd, 90_000); // $9
        assert_eq!(worth.haircut_bps, 1000);
        assert_eq!(response.total_equity_usd, 90_000);
    }

    #[test]
    fn build_account_state_response_high_decimals() {
        let mut state = AccountState::new(User::from(Principal::anonymous()));
        let asset_id = AssetId::from("ETH");
        state.set_balance(
            BalanceDomain::Settlement,
            asset_id.clone(),
            1_000_000_000_000_000_000,
        ); // 1 ETH (18 decimals)

        let mut configs = BTreeMap::new();
        configs.insert(
            asset_id.clone(),
            CollateralAssetConfig {
                asset_id: asset_id.clone(),
                asset: Asset::Icrc(Principal::anonymous()),
                symbol: "ETH".to_owned(),
                decimals: 18,
                is_enabled: true,
                oracle_id: None,
                allowed_balance_domains: default_domain_allowlist(),
            },
        );

        let mut metrics = BTreeMap::new();
        metrics.insert(
            asset_id.clone(),
            AssetMetrics {
                price_usd: DecimalValue {
                    value: 3_000_000_000, // $3000
                    decimals: 6,
                },
                haircut_bps: 2000, // 20% haircut
                latest_transfer_fee: None,
                insurance_fee_ratio: None,
                protocol_fee_ratio: None,
                last_updated_ns: None,
            },
        );

        let response = AccountService::build_account_state_response(
            state,
            BalanceDomain::Settlement,
            &configs,
            &metrics,
        )
        .unwrap();

        let worth = &response.assets[0];
        assert_eq!(worth.pre_haircut_value_usd, 30_000_000); // $3000
        assert_eq!(worth.value_usd, 24_000_000); // $2400 (3000 * 0.8)
    }

    #[test]
    fn build_account_state_response_low_decimals() {
        let mut state = AccountState::new(User::from(Principal::anonymous()));
        let asset_id = AssetId::from("USDC");
        state.set_balance(BalanceDomain::Settlement, asset_id.clone(), 1_000_000); // 1 USDC (6 decimals)

        let mut configs = BTreeMap::new();
        configs.insert(
            asset_id.clone(),
            CollateralAssetConfig {
                asset_id: asset_id.clone(),
                asset: Asset::Icrc(Principal::anonymous()),
                symbol: "USDC".to_owned(),
                decimals: 6,
                is_enabled: true,
                oracle_id: None,
                allowed_balance_domains: default_domain_allowlist(),
            },
        );

        let mut metrics = BTreeMap::new();
        metrics.insert(
            asset_id.clone(),
            AssetMetrics {
                price_usd: DecimalValue {
                    value: 1_000_000, // $1
                    decimals: 6,
                },
                haircut_bps: 0, // 0% haircut
                latest_transfer_fee: None,
                insurance_fee_ratio: None,
                protocol_fee_ratio: None,
                last_updated_ns: None,
            },
        );

        let response = AccountService::build_account_state_response(
            state,
            BalanceDomain::Settlement,
            &configs,
            &metrics,
        )
        .unwrap();

        let worth = &response.assets[0];
        assert_eq!(worth.pre_haircut_value_usd, 10_000); // $1
        assert_eq!(worth.value_usd, 10_000); // $1
    }

    #[test]
    fn high_haircut_with_decimal_scaling() {
        let mut state = AccountState::new(User::from(Principal::anonymous()));
        let asset_id = AssetId::from("icp");
        // 1 ICP (8 decimals)
        state.set_balance(BalanceDomain::Settlement, asset_id.clone(), 100_000_000);

        let mut configs = BTreeMap::new();
        configs.insert(
            asset_id.clone(),
            CollateralAssetConfig {
                asset_id: asset_id.clone(),
                asset: Asset::Icrc(Principal::anonymous()),
                symbol: "ICP".to_owned(),
                decimals: 8,
                is_enabled: true,
                oracle_id: None,
                allowed_balance_domains: default_domain_allowlist(),
            },
        );

        let mut metrics = BTreeMap::new();
        metrics.insert(
            asset_id.clone(),
            AssetMetrics {
                price_usd: DecimalValue {
                    value: 300,
                    decimals: 2,
                }, // $3.00
                haircut_bps: 9_000, // 90% haircut
                latest_transfer_fee: None,
                insurance_fee_ratio: None,
                protocol_fee_ratio: None,
                last_updated_ns: None,
            },
        );

        let response = AccountService::build_account_state_response(
            state,
            BalanceDomain::Settlement,
            &configs,
            &metrics,
        )
        .unwrap();

        let worth = &response.assets[0];
        // 1 ICP * $3.00 = $3.00 = 30_000 (scaled to 4 USD decimals)
        assert_eq!(worth.pre_haircut_value_usd, 30_000);
        // After 90% haircut (10% value remaining): $3.00 * 0.1 = $0.30 = 3_000
        assert_eq!(worth.value_usd, 3_000);
        assert_eq!(worth.haircut_bps, 9_000);
    }
}
