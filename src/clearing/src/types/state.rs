use std::collections::{BTreeMap, BTreeSet};

use candid::{CandidType, Principal};
use serde::{Deserialize, Serialize};
use shared::types::{
    AssetId, AssetMetrics, BalanceDomain, CollateralAssetConfig, DomainPolicy, OutcomeId, Price,
    Series, SeriesId,
};

use crate::{
    risk::state::RiskState,
    types::{
        event::Event,
        margin::{AccountState, Position},
        novation::{IncomingTransfer, IncomingTransferKey, OutgoingTransfer},
        payment::LedgerHistory,
        plans::{
            DepositPlan, FundWithdrawalPlan, MigrationKey, MigrationPlan, ReassignmentKey,
            ReassignmentPlan, SettlementPlan, WithdrawalPlan,
        },
        trade::{LimitOrder, OrderId, TradeId, TransferId},
        user::{DepositKey, User, WithdrawalKey},
    },
};

/// The proof of a position frozen by the flow that came before position transfers between
/// clearings (`crate::trade::novation`). Nothing issues one any more; the type stays for the
/// proofs a saved state may still hold.
#[derive(CandidType, Deserialize, Clone, Debug)]
pub struct PositionProof {
    /// Unique identifier for the transfer operation.
    pub transfer_id: TransferId,
    /// The user whose position is being proven.
    pub user: User,
    /// The unique identifier of the derivative series.
    pub series_id: SeriesId,
    /// The specific outcome for categorical markets.
    pub outcome_id: Option<OutcomeId>,
    /// The quantity of the position.
    pub qty: i128,
    /// The principal of the clearing canister that issued the proof.
    pub clearing_id: Principal,
    /// The cryptographic signature of the proof data.
    pub signature: Vec<u8>,
    /// Optional valuation price for the position.
    pub valuation_price: Option<Price>,
}

/// Global configuration for the Clearing canister.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct Config {
    /// One of the two parts of the settlement fee, in basis points (1 bp = 0.01%). They are
    /// charged together, and the default fund, the protocol tranche and the Treasury share the
    /// sum.
    pub insurance_fund_fee_ratio: u16,
    /// The other part of the settlement fee, in basis points.
    pub protocol_fee_ratio: u16,
    /// The principal of the EVM RPC canister.
    pub evm_rpc: Principal,
    /// The principal of the Chain Fusion Signer canister.
    pub signer_canister: Principal,
    /// The comprehensive configuration for the internal accounting ledger (vUSD).
    pub internal_ledger: CollateralAssetConfig,
    /// The economic epoch version.
    pub version: u32,
}

/// Represents the complete state of the clearing canister for persistence (V2).
#[derive(CandidType, Deserialize, Clone, Debug)]
pub struct StableState {
    /// The global configuration.
    pub config: Config,
    /// All active positions in the system.
    pub positions: Vec<Position>,
    /// Mapping of users to their account states.
    pub accounts: BTreeMap<User, AccountState>,
    /// Cached information about registered series.
    pub series: BTreeMap<SeriesId, Series>,
    /// A log of significant system events.
    pub events: Vec<Event>,
    /// Counter for generating unique identifiers.
    pub next_id: u64,
    /// The principal of the Series Registry canister.
    pub registry: Principal,
    /// Active plans for collateral deposits.
    pub deposit_plans: BTreeMap<DepositKey, DepositPlan>,
    /// Active plans for collateral withdrawals.
    pub withdrawal_plans: BTreeMap<WithdrawalKey, WithdrawalPlan>,
    /// Active plans for admin fund withdrawals.
    pub fund_withdrawal_plans: BTreeMap<String, FundWithdrawalPlan>,
    /// Tracked execution IDs to prevent double-processing of trades.
    pub executed_trades: BTreeMap<TradeId, u64>,
    /// Proofs of positions frozen by the flow that came before position transfers between
    /// clearings. Nothing adds to it any more.
    pub frozen_transfers: BTreeMap<TransferId, PositionProof>,
    /// Active plans for series settlement.
    pub settlement_plans: BTreeMap<SeriesId, SettlementPlan>,
    /// Active limit orders.
    pub limit_orders: BTreeMap<OrderId, LimitOrder>,
    /// What the insurance fund held, per asset, in a state saved before the default fund took its
    /// place. Always saved empty since (`migrations::default_fund`).
    pub insurance_fund: BTreeMap<AssetId, u128>,
    /// Accumulated fees in the treasury (main fund), per asset.
    pub treasury: BTreeMap<AssetId, u128>,
    /// Configuration for supported collateral assets.
    pub collateral_assets: BTreeMap<AssetId, CollateralAssetConfig>,
    /// Cached EVM addresses derived for principals.
    pub evm_addresses: BTreeMap<Principal, String>,
    /// Dynamic metrics for collateral assets.
    pub asset_metrics: BTreeMap<AssetId, AssetMetrics>,
    /// Per-domain policy configuration.
    pub domain_policies: BTreeMap<BalanceDomain, DomainPolicy>,
    /// Active domain migration plans.
    pub migration_plans: BTreeMap<MigrationKey, MigrationPlan>,
    /// Account reassignment plans. Optional so blobs written before account
    /// reassignment existed still decode (see `docs/ai/migrations.md`).
    pub reassignment_plans: Option<BTreeMap<ReassignmentKey, ReassignmentPlan>>,
    /// Principals allowed to read other principals' equity through
    /// `aggregate_total_equity`. Optional so blobs written before the list
    /// existed still decode (see `docs/ai/migrations.md`).
    pub equity_readers: Option<BTreeSet<Principal>>,
    /// Risk engine state. Optional so blobs written before the risk engine existed still decode
    /// (see `docs/ai/migrations.md`).
    pub risk: Option<RiskState>,
    /// `Some(true)` once the options of this state follow the margin model: absent in a blob
    /// written before, whose option positions and orders are closed once on restore (see
    /// `crate::migrations::options`).
    pub options_on_margin_model: Option<bool>,
    /// Position transfers whose legs leave this clearing. Optional so blobs written before
    /// transfers between clearings existed still decode (see `docs/ai/migrations.md`).
    pub outgoing_transfers: Option<BTreeMap<TransferId, OutgoingTransfer>>,
    /// The answers this clearing gave to the transfers offered to it. Optional for the same
    /// reason.
    pub incoming_transfers: Option<BTreeMap<IncomingTransferKey, IncomingTransfer>>,
    /// Per ledger, the index after the highest block it returned as a receipt (see
    /// `crate::memory::LEDGER_TIPS`). Optional so blobs written before it existed still decode
    /// (see `docs/ai/migrations.md`).
    pub ledger_tips: Option<BTreeMap<Principal, u64>>,
    /// Per ledger, how its history is read (see `crate::memory::LEDGER_HISTORIES`). Optional so
    /// blobs written before it existed still decode (see `docs/ai/migrations.md`).
    pub ledger_histories: Option<BTreeMap<Principal, LedgerHistory>>,
}
