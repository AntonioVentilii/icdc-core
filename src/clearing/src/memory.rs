use core::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

use candid::Principal;
use ic_cdk::{storage, trap};
use ic_cdk_timers::TimerId;
use shared::types::{
    Asset, AssetId, AssetMetrics, BalanceDomain, CollateralAssetConfig, DomainPolicy, Series,
    SeriesId,
};

use crate::{
    account::reassignment::ReassignmentMark,
    migrations::{
        default_fund::move_insurance_fund_to_default_fund,
        idle_plans::drop_plans_that_never_started, into_current,
        options::move_options_to_margin_model, LegacyStableState,
    },
    risk::{state::RiskState, waterfall::default_fund_account},
    trade::novation::rebuild_transfer_locks,
    types::{
        event::{Event, EventType, SeriesTradePoint, SeriesVolumeAggregate},
        leaderboard::{LeaderboardWindow, PnlAggregate},
        margin::{AccountState, Position, PositionKey, PositionsMap},
        novation::{IncomingTransfer, IncomingTransferKey, OutgoingTransfer},
        payment::LedgerHistory,
        plans::{
            DepositPlan, FundWithdrawalPlan, MigrationKey, MigrationPlan, PlanStatus,
            ReassignmentKey, ReassignmentPlan, SettlementPlan, WithdrawalPlan,
        },
        state::{Config, PositionProof, StableState},
        trade::{LimitOrder, OrderId, TradeId, TransferId},
        user::{DepositKey, User, WithdrawalKey},
    },
    utils::{operation_guard::OperationKey, system::now_ns},
};

pub(crate) fn default_config() -> Config {
    Config {
        insurance_fund_fee_ratio: 10,
        protocol_fee_ratio: 5,
        evm_rpc: Principal::anonymous(),
        signer_canister: Principal::anonymous(),
        internal_ledger: CollateralAssetConfig {
            asset_id: String::new(),
            asset: Asset::Icrc(Principal::anonymous()),
            symbol: String::new(),
            decimals: 0,
            is_enabled: false,
            oracle_id: None,
            allowed_balance_domains: vec![BalanceDomain::Settlement, BalanceDomain::Playground],
        },
        version: 0,
    }
}

thread_local! {
    pub static CONFIG: RefCell<Config> = RefCell::new(default_config());
    pub static POSITIONS: RefCell<PositionsMap> = const { RefCell::new(BTreeMap::new()) };
    pub static ACCOUNT_STATES: RefCell<BTreeMap<User, AccountState>> = const { RefCell::new(BTreeMap::new()) };
    pub static SERIES: RefCell<BTreeMap<SeriesId, Series>> = const { RefCell::new(BTreeMap::new()) };
    pub static EVENTS: RefCell<Vec<Event>> = const { RefCell::new(Vec::new()) };
    pub static NEXT_EVENT_ID: RefCell<u64> = const { RefCell::new(0) };
    /// Per-series price-history index: one [`SeriesTradePoint`] per executed
    /// trade, in execution order (ascending `event_id`). Derived entirely from
    /// the executed rows in `EVENTS`, so it is **not** persisted; it is rebuilt
    /// from `EVENTS` in `post_upgrade` via [`rebuild_series_trade_history`] and
    /// maintained incrementally on each trade. Lets `list_series_trade_history`
    /// serve a market's price history in O(log series + page) instead of
    /// scanning the whole event log per call.
    pub static SERIES_TRADE_HISTORY: RefCell<BTreeMap<SeriesId, Vec<SeriesTradePoint>>> = const { RefCell::new(BTreeMap::new()) };
    /// Per-series cumulative traded-volume totals (notional + trade count),
    /// maintained alongside [`SERIES_TRADE_HISTORY`] so `list_series_traded_volumes`
    /// reads `O(#series_ids)` instead of summing each series' tape per call. Same
    /// lifecycle as the trade index: a non-persisted projection of the executed
    /// rows in `EVENTS`, rebuilt in `post_upgrade` via
    /// [`rebuild_series_trade_history`] and folded incrementally on each trade.
    pub static SERIES_TRADED_VOLUME: RefCell<BTreeMap<SeriesId, SeriesVolumeAggregate>> = const { RefCell::new(BTreeMap::new()) };
    /// Per-window leaderboard index: realized settlement `PnL` aggregated per
    /// principal, keyed by `(window, period_id)` (see [`LeaderboardWindow`]).
    /// Each settled position folds its signed `cashflow_usd` into the current
    /// week, month, and all-time buckets. Like [`SERIES_TRADE_HISTORY`] this is
    /// a pure projection of the `Settled` rows in `EVENTS`, so it is **not**
    /// persisted; it is rebuilt from `EVENTS` in `post_upgrade` via
    /// [`rebuild_leaderboard`] and maintained incrementally as settlements emit
    /// events. Lets `list_leaderboard` rank a window without scanning the whole
    /// event log per call.
    pub static SETTLEMENT_LEADERBOARD: RefCell<BTreeMap<(LeaderboardWindow, u64), BTreeMap<User, PnlAggregate>>> = const { RefCell::new(BTreeMap::new()) };
    pub static REGISTRY_CANISTER: RefCell<Principal> = const { RefCell::new(Principal::anonymous()) };
    pub static DEPOSIT_PLANS: RefCell<BTreeMap<DepositKey, DepositPlan>> = const { RefCell::new(BTreeMap::new()) };
    pub static WITHDRAWAL_PLANS: RefCell<BTreeMap<WithdrawalKey, WithdrawalPlan>> = const { RefCell::new(BTreeMap::new()) };
    pub static FUND_WITHDRAWAL_PLANS: RefCell<BTreeMap<String, FundWithdrawalPlan>> = const { RefCell::new(BTreeMap::new()) };
    pub static EXECUTED_TRADES: RefCell<BTreeMap<TradeId, u64>> = const { RefCell::new(BTreeMap::new()) };
    pub static LIMIT_ORDERS: RefCell<BTreeMap<OrderId, LimitOrder>> = const { RefCell::new(BTreeMap::new()) };
    /// Proofs of positions frozen by the flow that came before position transfers between
    /// clearings (`crate::trade::novation`). Nothing adds to it any more; it is kept because an
    /// account named in one cannot be reassigned.
    pub static FROZEN_TRANSFERS: RefCell<BTreeMap<TransferId, PositionProof>> = const { RefCell::new(BTreeMap::new()) };
    /// Position transfers whose legs leave this clearing, by transfer id.
    pub static OUTGOING_TRANSFERS: RefCell<BTreeMap<TransferId, OutgoingTransfer>> = const { RefCell::new(BTreeMap::new()) };
    /// The answer this clearing gave to each transfer offered to it, by source clearing and
    /// transfer id.
    pub static INCOMING_TRANSFERS: RefCell<BTreeMap<IncomingTransferKey, IncomingTransfer>> = const { RefCell::new(BTreeMap::new()) };
    /// The positions held by an outgoing transfer that waits for its answer, with that
    /// transfer. Derived from [`OUTGOING_TRANSFERS`], so it is **not** persisted: it is rebuilt
    /// in `post_upgrade` via [`rebuild_transfer_locks`].
    pub static TRANSFER_LOCKS: RefCell<BTreeMap<PositionKey, TransferId>> = const { RefCell::new(BTreeMap::new()) };
    pub static SETTLEMENT_PLANS: RefCell<BTreeMap<SeriesId, SettlementPlan>> = const { RefCell::new(BTreeMap::new()) };
    pub static TREASURY: RefCell<BTreeMap<AssetId, u128>> = const { RefCell::new(BTreeMap::new()) };
    pub static COLLATERAL_ASSETS: RefCell<BTreeMap<AssetId, CollateralAssetConfig>> = const { RefCell::new(BTreeMap::new()) };
    pub static EVM_ADDRESSES: RefCell<BTreeMap<Principal, String>> = const { RefCell::new(BTreeMap::new()) };
    pub static ASSET_METRICS: RefCell<BTreeMap<AssetId, AssetMetrics>> = const { RefCell::new(BTreeMap::new()) };
    pub static DOMAIN_POLICIES: RefCell<BTreeMap<BalanceDomain, DomainPolicy>> = const { RefCell::new(BTreeMap::new()) };
    pub static MIGRATION_PLANS: RefCell<BTreeMap<MigrationKey, MigrationPlan>> = const { RefCell::new(BTreeMap::new()) };
    /// Account reassignment plans, keyed by the principal the account is moved
    /// away from plus the controller-provided reassignment id.
    pub static REASSIGNMENT_PLANS: RefCell<BTreeMap<ReassignmentKey, ReassignmentPlan>> = const { RefCell::new(BTreeMap::new()) };
    /// Per-principal reassignment bookkeeping, read by every user-facing
    /// mutation that can be suspended at an await (see
    /// [`ReassignmentGuard`](crate::account::reassignment::ReassignmentGuard)).
    /// Derived from [`REASSIGNMENT_PLANS`], so it is **not** persisted: the lock
    /// flags are rebuilt in `post_upgrade` via [`rebuild_reassignment_marks`],
    /// and generations restart from zero because no suspended call survives an
    /// upgrade to revalidate against them.
    pub static REASSIGNMENT_MARKS: RefCell<BTreeMap<User, ReassignmentMark>> = const { RefCell::new(BTreeMap::new()) };
    /// Keys held by an [`OperationGuard`](crate::utils::operation_guard::OperationGuard)
    /// of a call still in flight. **Not** persisted: an upgrade discards every
    /// suspended call, and the guards they held with them.
    pub(crate) static IN_FLIGHT_OPERATIONS: RefCell<BTreeSet<OperationKey>> = const { RefCell::new(BTreeSet::new()) };
    /// The heartbeat timer armed for the next beat of the risk engine, with the time it is due
    /// (`crate::risk::heartbeat`), so a shorter interval can re-arm it at once. **Not**
    /// persisted: timers do not survive an upgrade, and `post_upgrade` arms a new one.
    pub(crate) static HEARTBEAT_TIMER: RefCell<Option<(TimerId, u64)>> = const { RefCell::new(None) };
    /// Principals allowed to read other principals' equity through
    /// [`aggregate_total_equity`](crate::api::account::aggregate_total_equity),
    /// set by a controller. Persisted with the rest of the state.
    pub static EQUITY_READERS: RefCell<BTreeSet<Principal>> = const { RefCell::new(BTreeSet::new()) };
    /// Per ledger, the index after the highest block that ledger has returned
    /// to this canister as the receipt of a transfer. A transfer sent later
    /// lands at or above it, which is where the search for it starts
    /// ([`ledger_tip`]). Persisted with the rest of the state.
    pub static LEDGER_TIPS: RefCell<BTreeMap<Principal, u64>> = const { RefCell::new(BTreeMap::new()) };
    /// Per ledger, how its history is read, as the ledger itself declared it
    /// ([`ledger_history`]). Persisted with the rest of the state.
    pub static LEDGER_HISTORIES: RefCell<BTreeMap<Principal, LedgerHistory>> = const { RefCell::new(BTreeMap::new()) };
    /// Risk engine state (`docs/risk/margin-model.md`, phase 1): roles, parameters, timelock, price history.
    pub static RISK_STATE: RefCell<RiskState> = RefCell::new(RiskState::default());
}

/// Returns the cached transfer fee for `asset_id`, if one has been recorded.
///
/// This is the fee the clearing canister believes the ledger currently charges
/// ([`AssetMetrics::latest_transfer_fee`]). It is populated by
/// `refresh_icrc_asset_metadata` and self-healed by the ICRC transfer handler on
/// `BadFee` (see [`crate::assets::icrc::IcrcHandler::transfer`]).
#[must_use]
pub fn cached_transfer_fee(asset_id: &AssetId) -> Option<u128> {
    ASSET_METRICS.with(|m| {
        m.borrow()
            .get(asset_id)
            .and_then(|metrics| metrics.latest_transfer_fee)
    })
}

/// Records the ledger's authoritative transfer fee for `asset_id` after a
/// `BadFee` rejection, so the next transfer sends the corrected value.
///
/// No-op when the asset has no metrics entry: the cache is a best-effort
/// optimisation and an absent entry simply means the next transfer falls back to
/// letting the ledger apply its own fee.
pub fn update_cached_transfer_fee(asset_id: &AssetId, fee: u128) {
    ASSET_METRICS.with(|m| {
        if let Some(metrics) = m.borrow_mut().get_mut(asset_id) {
            metrics.latest_transfer_fee = Some(fee);
            metrics.last_updated_ns = Some(now_ns());
        }
    });
}

/// Records that `ledger` returned `block` as the receipt of a transfer.
pub fn note_ledger_block(ledger: Principal, block: u128) {
    let after = u64::try_from(block).map_or(u64::MAX, |block| block.saturating_add(1));
    LEDGER_TIPS.with(|tips| {
        let mut tips = tips.borrow_mut();
        let tip = tips.entry(ledger).or_insert(0);
        *tip = (*tip).max(after);
    });
}

/// The lowest block of `ledger` a transfer sent from now on can land in, as
/// far as this canister has seen: `0` for a ledger it has no receipt from.
#[must_use]
pub fn ledger_tip(ledger: &Principal) -> u64 {
    LEDGER_TIPS.with(|tips| tips.borrow().get(ledger).copied().unwrap_or(0))
}

/// Records how the history of `ledger` is read.
pub fn note_ledger_history(ledger: Principal, history: LedgerHistory) {
    LEDGER_HISTORIES.with(|histories| histories.borrow_mut().insert(ledger, history));
}

/// How the history of `ledger` is read, once the ledger has been asked.
#[must_use]
pub fn ledger_history(ledger: &Principal) -> Option<LedgerHistory> {
    LEDGER_HISTORIES.with(|histories| histories.borrow().get(ledger).copied())
}

pub fn save_state() {
    let config: Config = CONFIG.with(|c| c.borrow().clone());
    let positions: Vec<Position> = POSITIONS.with(|p| p.borrow().values().cloned().collect());
    let accounts: BTreeMap<User, AccountState> = ACCOUNT_STATES.with(|a| a.borrow().clone());
    let series: BTreeMap<SeriesId, Series> = SERIES.with(|s| s.borrow().clone());
    let events: Vec<Event> = EVENTS.with(|e| e.borrow().clone());
    let next_id: u64 = NEXT_EVENT_ID.with(|id| *id.borrow());
    let registry: Principal = REGISTRY_CANISTER.with(|r| *r.borrow());
    let deposit_plans: BTreeMap<DepositKey, DepositPlan> =
        DEPOSIT_PLANS.with(|d| d.borrow().clone());
    let withdrawal_plans: BTreeMap<WithdrawalKey, WithdrawalPlan> =
        WITHDRAWAL_PLANS.with(|w| w.borrow().clone());
    let fund_withdrawal_plans: BTreeMap<String, FundWithdrawalPlan> =
        FUND_WITHDRAWAL_PLANS.with(|f| f.borrow().clone());
    let executed_trades: BTreeMap<TradeId, u64> = EXECUTED_TRADES.with(|t| t.borrow().clone());
    let frozen_transfers: BTreeMap<TransferId, PositionProof> =
        FROZEN_TRANSFERS.with(|t| t.borrow().clone());
    let outgoing_transfers: BTreeMap<TransferId, OutgoingTransfer> =
        OUTGOING_TRANSFERS.with(|t| t.borrow().clone());
    let incoming_transfers: BTreeMap<IncomingTransferKey, IncomingTransfer> =
        INCOMING_TRANSFERS.with(|t| t.borrow().clone());
    let settlement_plans: BTreeMap<SeriesId, SettlementPlan> =
        SETTLEMENT_PLANS.with(|s| s.borrow().clone());
    let limit_orders: BTreeMap<OrderId, LimitOrder> = LIMIT_ORDERS.with(|l| l.borrow().clone());
    let treasury: BTreeMap<AssetId, u128> = TREASURY.with(|f| f.borrow().clone());
    let collateral_assets: BTreeMap<AssetId, CollateralAssetConfig> =
        COLLATERAL_ASSETS.with(|f| f.borrow().clone());
    let evm_addresses: BTreeMap<Principal, String> = EVM_ADDRESSES.with(|f| f.borrow().clone());
    let asset_metrics: BTreeMap<AssetId, AssetMetrics> = ASSET_METRICS.with(|f| f.borrow().clone());
    let domain_policies: BTreeMap<BalanceDomain, DomainPolicy> =
        DOMAIN_POLICIES.with(|f| f.borrow().clone());
    let migration_plans: BTreeMap<MigrationKey, MigrationPlan> =
        MIGRATION_PLANS.with(|f| f.borrow().clone());
    let reassignment_plans: BTreeMap<ReassignmentKey, ReassignmentPlan> =
        REASSIGNMENT_PLANS.with(|f| f.borrow().clone());
    let equity_readers: BTreeSet<Principal> = EQUITY_READERS.with(|f| f.borrow().clone());
    let risk: RiskState = RISK_STATE.with(|f| f.borrow().clone());
    let ledger_tips: BTreeMap<Principal, u64> = LEDGER_TIPS.with(|f| f.borrow().clone());
    let ledger_histories: BTreeMap<Principal, LedgerHistory> =
        LEDGER_HISTORIES.with(|f| f.borrow().clone());
    let state = StableState {
        config,
        positions,
        accounts,
        series,
        events,
        next_id,
        registry,
        deposit_plans,
        withdrawal_plans,
        fund_withdrawal_plans,
        executed_trades,
        frozen_transfers,
        settlement_plans,
        limit_orders,
        // The default fund is the cash of its account (`crate::risk::waterfall`); what a state
        // written before held here was moved there on restore.
        insurance_fund: BTreeMap::new(),
        treasury,
        collateral_assets,
        evm_addresses,
        asset_metrics,
        domain_policies,
        migration_plans,
        reassignment_plans: Some(reassignment_plans),
        equity_readers: Some(equity_readers),
        risk: Some(risk),
        options_on_margin_model: Some(true),
        outgoing_transfers: Some(outgoing_transfers),
        incoming_transfers: Some(incoming_transfers),
        ledger_tips: Some(ledger_tips),
        ledger_histories: Some(ledger_histories),
    };

    #[expect(
        clippy::expect_used,
        reason = "baseline of the quality gate: trapping in an upgrade hook rolls the upgrade back, which is the intended failure"
    )]
    storage::stable_save((state,)).expect("Save failed");
}

pub fn restore_state() {
    // Try the current schema first. On failure, fall back to the pre-resolution
    // schema and backfill `Series::resolution` (see `crate::migrations`).
    let state = match storage::stable_restore::<(StableState,)>() {
        Ok((s,)) => s,
        Err(current_err) => match storage::stable_restore::<(LegacyStableState,)>() {
            Ok((legacy,)) => into_current(legacy),
            // Surface BOTH decode errors: which schema was expected to win
            // depends on the deployed version, so keeping both makes a failed
            // post_upgrade decode debuggable.
            Err(legacy_err) => trap(format!(
                "Failed to restore stable state: current-schema decode failed \
                 ({current_err:?}); legacy-schema decode failed ({legacy_err:?})"
            )),
        },
    };

    let state = drop_plans_that_never_started(move_options_to_margin_model(state));
    // Trapping here rolls the upgrade back, with the insurance fund where it was.
    let state = move_insurance_fund_to_default_fund(state, default_fund_account())
        .unwrap_or_else(|_| trap("The insurance fund does not fit the default fund's account"));

    let StableState {
        config,
        positions,
        accounts,
        series,
        events,
        next_id,
        registry,
        deposit_plans,
        withdrawal_plans,
        fund_withdrawal_plans,
        executed_trades,
        frozen_transfers,
        settlement_plans,
        limit_orders,
        insurance_fund: _,
        treasury,
        collateral_assets,
        evm_addresses,
        asset_metrics,
        domain_policies,
        migration_plans,
        reassignment_plans,
        equity_readers,
        risk,
        options_on_margin_model: _,
        outgoing_transfers,
        incoming_transfers,
        ledger_tips,
        ledger_histories,
    } = state;

    POSITIONS.with(|p: &RefCell<PositionsMap>| {
        let mut p = p.borrow_mut();
        for pos in positions {
            p.insert(
                (pos.user, pos.series_id.clone(), pos.outcome_id.clone()),
                pos,
            );
        }
    });

    CONFIG.with(|c| *c.borrow_mut() = config);
    ACCOUNT_STATES.with(|a| *a.borrow_mut() = accounts);
    SERIES.with(|s| *s.borrow_mut() = series);
    EVENTS.with(|e| *e.borrow_mut() = events);
    NEXT_EVENT_ID.with(|id| *id.borrow_mut() = next_id);
    rebuild_series_trade_history();
    rebuild_leaderboard();
    REGISTRY_CANISTER.with(|r| *r.borrow_mut() = registry);
    DEPOSIT_PLANS.with(|d| *d.borrow_mut() = deposit_plans);
    WITHDRAWAL_PLANS.with(|w| *w.borrow_mut() = withdrawal_plans);
    FUND_WITHDRAWAL_PLANS.with(|f| *f.borrow_mut() = fund_withdrawal_plans);
    EXECUTED_TRADES.with(|t| *t.borrow_mut() = executed_trades);
    FROZEN_TRANSFERS.with(|t| *t.borrow_mut() = frozen_transfers);
    OUTGOING_TRANSFERS.with(|t| *t.borrow_mut() = outgoing_transfers.unwrap_or_default());
    INCOMING_TRANSFERS.with(|t| *t.borrow_mut() = incoming_transfers.unwrap_or_default());
    rebuild_transfer_locks();
    SETTLEMENT_PLANS.with(|s| *s.borrow_mut() = settlement_plans);
    LIMIT_ORDERS.with(|l| *l.borrow_mut() = limit_orders);
    TREASURY.with(|f| *f.borrow_mut() = treasury);
    COLLATERAL_ASSETS.with(|f| *f.borrow_mut() = collateral_assets);
    EVM_ADDRESSES.with(|f| *f.borrow_mut() = evm_addresses);
    ASSET_METRICS.with(|f| *f.borrow_mut() = asset_metrics);
    DOMAIN_POLICIES.with(|f| *f.borrow_mut() = domain_policies);
    MIGRATION_PLANS.with(|f| *f.borrow_mut() = migration_plans);
    REASSIGNMENT_PLANS.with(|f| *f.borrow_mut() = reassignment_plans.unwrap_or_default());
    EQUITY_READERS.with(|f| *f.borrow_mut() = equity_readers.unwrap_or_default());
    RISK_STATE.with(|f| *f.borrow_mut() = risk.unwrap_or_default());
    LEDGER_TIPS.with(|f| *f.borrow_mut() = ledger_tips.unwrap_or_default());
    LEDGER_HISTORIES.with(|f| *f.borrow_mut() = ledger_histories.unwrap_or_default());
    rebuild_reassignment_marks();
}

/// Re-locks the principals of every reassignment that had not finalised when
/// the canister was upgraded, so a resumed custody sweep still runs against a
/// source account nobody can feed.
///
/// [`REASSIGNMENT_MARKS`] is a projection of [`REASSIGNMENT_PLANS`] and is not
/// persisted; `restore_state` reconstructs it once the plans are loaded.
pub(crate) fn rebuild_reassignment_marks() {
    REASSIGNMENT_MARKS.with(|marks| {
        let mut marks = marks.borrow_mut();
        marks.clear();

        REASSIGNMENT_PLANS.with(|plans| {
            for plan in plans.borrow().values() {
                if plan.status == PlanStatus::Finalised {
                    continue;
                }
                for user in [plan.old_owner, plan.new_owner] {
                    marks.entry(user).or_default().locked = true;
                }
            }
        });
    });
}

/// Records an executed trade in the per-series price-history index
/// ([`SERIES_TRADE_HISTORY`]). Called once per trade from the execution path.
///
/// Trades execute in monotonically increasing `event_id` order, so appending
/// keeps each series' vector sorted without a re-sort.
pub(crate) fn index_executed_trade(series_id: &SeriesId, point: SeriesTradePoint) {
    // Fold this trade's notional into the per-series aggregate before the point
    // is moved into the history vector, so the volume totals stay in lockstep
    // with the index they accompany.
    let notional = point.notional_usd_base();

    SERIES_TRADED_VOLUME.with(|agg| {
        agg.borrow_mut()
            .entry(series_id.clone())
            .or_default()
            .record(notional);
    });

    SERIES_TRADE_HISTORY.with(|idx| {
        idx.borrow_mut()
            .entry(series_id.clone())
            .or_default()
            .push(point);
    });
}

/// Rebuilds [`SERIES_TRADE_HISTORY`] from the executed rows in `EVENTS`.
///
/// The index is a pure projection of `EVENTS`, so it is not part of the
/// persisted [`StableState`]; `restore_state` reconstructs it after `EVENTS` is
/// loaded. Each executed trade has two rows sharing one `event_id` (buyer with
/// `qty > 0`, seller with `qty < 0`); selecting the `qty > 0` row collapses the
/// pair to a single point per trade. Vectors are sorted by `event_id` to stay
/// robust to any future change in `EVENTS` ordering.
pub(crate) fn rebuild_series_trade_history() {
    SERIES_TRADE_HISTORY.with(|idx| {
        SERIES_TRADED_VOLUME.with(|agg| {
            let mut idx = idx.borrow_mut();
            let mut agg = agg.borrow_mut();
            idx.clear();
            agg.clear();

            EVENTS.with(|events| {
                for e in events.borrow().iter() {
                    if matches!(e.event_type, EventType::Executed) && e.qty > 0 {
                        let point = SeriesTradePoint {
                            event_id: e.event_id,
                            price: e.price.clone(),
                            qty: e.qty,
                            timestamp: e.timestamp,
                        };

                        // The notional sum is order-independent, so folding here
                        // (before the per-series sort below) is fine.
                        agg.entry(e.series_id.clone())
                            .or_default()
                            .record(point.notional_usd_base());

                        idx.entry(e.series_id.clone()).or_default().push(point);
                    }
                }
            });

            for points in idx.values_mut() {
                points.sort_by_key(|p| p.event_id);
            }
        });
    });
}

/// Folds a single settled position into the leaderboard index, adding its
/// signed `cashflow_usd` to the user's current week, month, and all-time
/// aggregates. The period is derived from `timestamp`, so the buckets a
/// settlement lands in are fixed at settlement time and independent of when the
/// leaderboard is later queried.
fn record_settled_pnl(
    idx: &mut BTreeMap<(LeaderboardWindow, u64), BTreeMap<User, PnlAggregate>>,
    user: User,
    cashflow_usd: i128,
    timestamp: u64,
) {
    for window in LeaderboardWindow::ALL {
        let period = window.period_id(timestamp);
        idx.entry((window, period))
            .or_default()
            .entry(user)
            .or_default()
            .record(cashflow_usd);
    }
}

/// Indexes the rows of a freshly emitted batch of events that realise cash
/// ([`EventType::realises_cash`]: `Settled` and `Redeemed`) into
/// [`SETTLEMENT_LEADERBOARD`]. Called at each site that appends such events
/// to `EVENTS` (live settlement, the one-shot backfill, the redemption of a
/// complete set), so the leaderboard stays current between upgrades. Other
/// events are ignored. The `qty` of such an event is the signed cash it
/// realised.
pub(crate) fn index_settled_events(events: &[Event]) {
    SETTLEMENT_LEADERBOARD.with(|idx| {
        let mut idx = idx.borrow_mut();
        for e in events {
            if e.event_type.realises_cash() {
                record_settled_pnl(&mut idx, e.user, e.qty, e.timestamp);
            }
        }
    });
}

/// Rebuilds [`SETTLEMENT_LEADERBOARD`] from the rows in `EVENTS` that realise
/// cash (`Settled` and `Redeemed`).
///
/// The index is a pure projection of `EVENTS`, so it is not part of the
/// persisted [`StableState`]; `restore_state` reconstructs it after `EVENTS` is
/// loaded. Period bucketing is a deterministic function of each event's
/// `timestamp`, so the rebuild reproduces exactly the buckets the incremental
/// maintenance produced.
pub(crate) fn rebuild_leaderboard() {
    SETTLEMENT_LEADERBOARD.with(|idx| {
        let mut idx = idx.borrow_mut();
        idx.clear();

        EVENTS.with(|events| {
            for e in events.borrow().iter() {
                if e.event_type.realises_cash() {
                    record_settled_pnl(&mut idx, e.user, e.qty, e.timestamp);
                }
            }
        });
    });
}
