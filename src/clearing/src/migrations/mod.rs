//! One-shot, quarantined stable-state migration for the clearing canister.
//!
//! Clearing persists [`StableState`] via candid and previously traps on any
//! decode failure. Adding the compulsory `Series::resolution` field makes
//! pre-resolution blobs undecodable into the current `StableState` (candid
//! rejects a missing non-optional field). [`LegacyStableState`] mirrors the
//! historical shape, where [`LegacySeries`] is what keeps it from decoding as
//! the current one (the fields added since are optional), so old state can be decoded and converted
//! via [`into_current`], backfilling `resolution` from each series' description.
//!
//! # Retirement
//!
//! Delete this module once every deployed clearing canister has been upgraded
//! past the release that introduced `Series::resolution`. See
//! `docs/ai/migrations.md` for the convention.

pub mod default_fund;
pub mod idle_plans;
pub mod options;

use std::collections::BTreeMap;

use candid::{CandidType, Principal};
use serde::Deserialize;
use shared::{
    migrations::{upgrade_series, LegacySeries},
    types::{
        AssetId, AssetMetrics, BalanceDomain, CollateralAssetConfig, DomainPolicy, Series, SeriesId,
    },
};

use crate::types::{
    event::Event,
    margin::{AccountState, Position},
    plans::{
        DepositPlan, FundWithdrawalPlan, MigrationKey, MigrationPlan, SettlementPlan,
        WithdrawalPlan,
    },
    state::{Config, PositionProof, StableState},
    trade::{LimitOrder, OrderId, TradeId, TransferId},
    user::{DepositKey, User, WithdrawalKey},
};

/// Pre-`resolution` mirror of [`StableState`]: `series` holds [`LegacySeries`]
/// (the pre-`resolution` series shape), and the fields added since are absent.
#[derive(CandidType, Deserialize, Clone, Debug)]
pub struct LegacyStableState {
    pub config: Config,
    pub positions: Vec<Position>,
    pub accounts: BTreeMap<User, AccountState>,
    pub series: BTreeMap<SeriesId, LegacySeries>,
    pub events: Vec<Event>,
    pub next_id: u64,
    pub registry: Principal,
    pub deposit_plans: BTreeMap<DepositKey, DepositPlan>,
    pub withdrawal_plans: BTreeMap<WithdrawalKey, WithdrawalPlan>,
    pub fund_withdrawal_plans: BTreeMap<String, FundWithdrawalPlan>,
    pub executed_trades: BTreeMap<TradeId, u64>,
    pub frozen_transfers: BTreeMap<TransferId, PositionProof>,
    pub accepted_transfers: BTreeMap<TransferId, bool>,
    pub settlement_plans: BTreeMap<SeriesId, SettlementPlan>,
    pub limit_orders: BTreeMap<OrderId, LimitOrder>,
    pub insurance_fund: BTreeMap<AssetId, u128>,
    pub treasury: BTreeMap<AssetId, u128>,
    pub collateral_assets: BTreeMap<AssetId, CollateralAssetConfig>,
    pub evm_addresses: BTreeMap<Principal, String>,
    pub asset_metrics: BTreeMap<AssetId, AssetMetrics>,
    pub domain_policies: BTreeMap<BalanceDomain, DomainPolicy>,
    pub migration_plans: BTreeMap<MigrationKey, MigrationPlan>,
}

/// Converts a decoded pre-resolution [`LegacyStableState`] into the current
/// [`StableState`], backfilling `resolution` on every cached series and moving
/// all other state across verbatim.
#[must_use]
pub fn into_current(legacy: LegacyStableState) -> StableState {
    let series: BTreeMap<SeriesId, Series> = legacy
        .series
        .into_iter()
        .map(|(id, s)| (id, upgrade_series(s)))
        .collect();

    StableState {
        config: legacy.config,
        positions: legacy.positions,
        accounts: legacy.accounts,
        series,
        events: legacy.events,
        next_id: legacy.next_id,
        registry: legacy.registry,
        deposit_plans: legacy.deposit_plans,
        withdrawal_plans: legacy.withdrawal_plans,
        fund_withdrawal_plans: legacy.fund_withdrawal_plans,
        executed_trades: legacy.executed_trades,
        frozen_transfers: legacy.frozen_transfers,
        settlement_plans: legacy.settlement_plans,
        limit_orders: legacy.limit_orders,
        insurance_fund: legacy.insurance_fund,
        treasury: legacy.treasury,
        collateral_assets: legacy.collateral_assets,
        evm_addresses: legacy.evm_addresses,
        asset_metrics: legacy.asset_metrics,
        domain_policies: legacy.domain_policies,
        migration_plans: legacy.migration_plans,
        reassignment_plans: None,
        equity_readers: None,
        risk: None,
        options_on_margin_model: None,
        outgoing_transfers: None,
        incoming_transfers: None,
        ledger_tips: None,
        ledger_histories: None,
    }
}

#[cfg(test)]
mod tests {
    use candid::{decode_one, encode_one};
    use shared::{
        migrations::NO_RESOLUTION_PLACEHOLDER,
        types::{Description, PayoffType, PayoutUnit, TradingAccess},
    };

    use super::*;
    use crate::{
        memory::default_config,
        risk::state::RiskState,
        types::plans::{ReassignmentKey, ReassignmentPlan},
    };

    /// The shape of [`StableState`] just before the risk engine: every field except `risk`.
    #[derive(CandidType, Deserialize, Clone, Debug)]
    struct PreRiskStableState {
        config: Config,
        positions: Vec<Position>,
        accounts: BTreeMap<User, AccountState>,
        series: BTreeMap<SeriesId, Series>,
        events: Vec<Event>,
        next_id: u64,
        registry: Principal,
        deposit_plans: BTreeMap<DepositKey, DepositPlan>,
        withdrawal_plans: BTreeMap<WithdrawalKey, WithdrawalPlan>,
        fund_withdrawal_plans: BTreeMap<String, FundWithdrawalPlan>,
        executed_trades: BTreeMap<TradeId, u64>,
        frozen_transfers: BTreeMap<TransferId, PositionProof>,
        accepted_transfers: BTreeMap<TransferId, bool>,
        settlement_plans: BTreeMap<SeriesId, SettlementPlan>,
        limit_orders: BTreeMap<OrderId, LimitOrder>,
        insurance_fund: BTreeMap<AssetId, u128>,
        treasury: BTreeMap<AssetId, u128>,
        collateral_assets: BTreeMap<AssetId, CollateralAssetConfig>,
        evm_addresses: BTreeMap<Principal, String>,
        asset_metrics: BTreeMap<AssetId, AssetMetrics>,
        domain_policies: BTreeMap<BalanceDomain, DomainPolicy>,
        migration_plans: BTreeMap<MigrationKey, MigrationPlan>,
        reassignment_plans: Option<BTreeMap<ReassignmentKey, ReassignmentPlan>>,
    }

    impl From<StableState> for PreRiskStableState {
        fn from(s: StableState) -> Self {
            Self {
                config: s.config,
                positions: s.positions,
                accounts: s.accounts,
                series: s.series,
                events: s.events,
                next_id: s.next_id,
                registry: s.registry,
                deposit_plans: s.deposit_plans,
                withdrawal_plans: s.withdrawal_plans,
                fund_withdrawal_plans: s.fund_withdrawal_plans,
                executed_trades: s.executed_trades,
                frozen_transfers: s.frozen_transfers,
                accepted_transfers: BTreeMap::new(),
                settlement_plans: s.settlement_plans,
                limit_orders: s.limit_orders,
                insurance_fund: s.insurance_fund,
                treasury: s.treasury,
                collateral_assets: s.collateral_assets,
                evm_addresses: s.evm_addresses,
                asset_metrics: s.asset_metrics,
                domain_policies: s.domain_policies,
                migration_plans: s.migration_plans,
                reassignment_plans: s.reassignment_plans,
            }
        }
    }

    fn legacy_series(id: &str, description: Description) -> LegacySeries {
        LegacySeries {
            series_id: SeriesId::from(id.to_owned()),
            underlying: "ICP".to_owned(),
            expiry_ns: 1_000,
            payoff_type: PayoffType::Binary,
            strike: None,
            price_precision: 8,
            payout_unit: PayoutUnit::usd(),
            outcomes: None,
            oracle_source: "oracle".to_owned(),
            creator: Principal::anonymous(),
            created_at_ns: 0,
            title: "t".to_owned(),
            description,
            icon_url: None,
            banner_url: None,
            balance_domain: BalanceDomain::Settlement,
            trading_access: vec![TradingAccess::Open],
            engine_id: None,
            forked_from: None,
            locale: None,
        }
    }

    pub(super) fn legacy_state(series: BTreeMap<SeriesId, LegacySeries>) -> LegacyStableState {
        LegacyStableState {
            config: default_config(),
            positions: Vec::new(),
            accounts: BTreeMap::new(),
            series,
            events: Vec::new(),
            next_id: 42,
            registry: Principal::anonymous(),
            deposit_plans: BTreeMap::new(),
            withdrawal_plans: BTreeMap::new(),
            fund_withdrawal_plans: BTreeMap::new(),
            executed_trades: BTreeMap::new(),
            frozen_transfers: BTreeMap::new(),
            accepted_transfers: BTreeMap::new(),
            settlement_plans: BTreeMap::new(),
            limit_orders: BTreeMap::new(),
            insurance_fund: BTreeMap::new(),
            treasury: BTreeMap::new(),
            collateral_assets: BTreeMap::new(),
            evm_addresses: BTreeMap::new(),
            asset_metrics: BTreeMap::new(),
            domain_policies: BTreeMap::new(),
            migration_plans: BTreeMap::new(),
        }
    }

    /// A pre-resolution clearing blob must decode through [`LegacyStableState`]
    /// and convert into the current state with `resolution` backfilled and all
    /// other fields preserved.
    #[test]
    fn legacy_state_round_trips_and_backfills_resolution() {
        let mut series = BTreeMap::new();
        series.insert(
            SeriesId::from("with_desc".to_owned()),
            legacy_series("with_desc", Description::plain("Settles at expiry")),
        );
        series.insert(
            SeriesId::from("empty_desc".to_owned()),
            legacy_series("empty_desc", Description::plain("")),
        );

        let bytes = encode_one(legacy_state(series)).unwrap();

        // The new schema cannot decode a pre-resolution blob (compulsory field
        // missing), which is exactly why the legacy fallback exists.
        assert!(decode_one::<StableState>(&bytes).is_err());

        let decoded: LegacyStableState = decode_one(&bytes).unwrap();
        let current = into_current(decoded);

        assert_eq!(current.next_id, 42);
        assert_eq!(
            current.series[&SeriesId::from("with_desc".to_owned())]
                .resolution
                .clause,
            "Settles at expiry"
        );
        assert_eq!(
            current.series[&SeriesId::from("empty_desc".to_owned())]
                .resolution
                .clause,
            NO_RESOLUTION_PLACEHOLDER
        );
    }

    /// The risk state is an optional field: state written before the risk engine existed restores
    /// the default `RiskState`, and a populated one survives a save and restore.
    #[test]
    fn risk_state_is_optional_and_round_trips() {
        let mut state = into_current(legacy_state(BTreeMap::new()));
        assert!(state.risk.is_none());
        let decoded: StableState = decode_one(&encode_one(state.clone()).unwrap()).unwrap();
        assert_eq!(decoded.risk.unwrap_or_default(), RiskState::default());

        let mut risk = RiskState::default();
        risk.risk_admins.insert(Principal::from_slice(&[7]));
        state.risk = Some(risk.clone());
        let decoded: StableState = decode_one(&encode_one(state).unwrap()).unwrap();
        assert_eq!(decoded.risk, Some(risk));
    }

    /// A blob written by the release before the risk engine has no `risk` field at all (not an
    /// encoded `null`). It must decode into the current [`StableState`] with `risk` absent and
    /// every other field intact.
    #[test]
    fn a_pre_risk_blob_decodes_without_the_risk_field() {
        let mut series = BTreeMap::new();
        series.insert(
            SeriesId::from("s".to_owned()),
            legacy_series("s", Description::plain("Settles at expiry")),
        );
        let mut current = into_current(legacy_state(series));
        current.reassignment_plans = Some(BTreeMap::new());
        let expected = encode_one(current.clone()).unwrap();

        let bytes = encode_one(PreRiskStableState::from(current)).unwrap();
        let decoded: StableState = decode_one(&bytes).unwrap();

        assert!(decoded.risk.is_none());
        // Nor does it carry the marker of `options`, so its option positions are closed once.
        assert!(decoded.options_on_margin_model.is_none());
        assert_eq!(decoded.next_id, 42);
        assert!(decoded
            .reassignment_plans
            .as_ref()
            .is_some_and(BTreeMap::is_empty));
        // Re-encoding gives the bytes of the original state: no other field was lost or changed.
        assert_eq!(encode_one(decoded).unwrap(), expected);
    }
}
