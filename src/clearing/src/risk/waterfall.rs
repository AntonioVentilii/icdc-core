//! The default fund's account and the default waterfall applied to the accounts
//! (`docs/risk/margin-model.md`, section 10.5; `docs/plans/margin-liquidation-implementation.md`).
//!
//! The fund of a balance domain is the cash of one account, owned by the clearing canister
//! itself: no caller is ever that principal, so nothing but the code here moves it. Fees and
//! contributions raise it, the waterfall draws on it.

use std::collections::BTreeMap;

use candid::CandidType;
use serde::{Deserialize, Serialize};
use shared::{
    constants::DAY_NS,
    types::{AssetId, AssetMetrics, BalanceDomain, CollateralAssetConfig, Price, SeriesId},
};

use crate::{
    memory::{
        ACCOUNT_STATES, ASSET_METRICS, COLLATERAL_ASSETS, EVENTS, NEXT_EVENT_ID, POSITIONS,
        RISK_STATE, SERIES, SETTLEMENT_PLANS, TREASURY,
    },
    risk::default_fund::{cover_shortfall, split_fee, WaterfallCause, WaterfallRecord},
    trade::orders::cancel_resting_orders,
    types::{
        errors::AmountOverflow,
        event::{Event, EventType},
        margin::AccountState,
        user::User,
    },
    utils::{
        amounts::{add, add_signed, collateral_value, signed, sub_signed, sum},
        system::canister_id,
        vusd::get_internal_asset_id,
    },
};

/// The account that holds the default fund of every balance domain: the clearing canister's own
/// principal.
#[must_use]
pub fn default_fund_account() -> User {
    User(canister_id())
}

/// Whether `user` is the default fund's account. Every path where one principal names another's
/// account asks this and refuses it.
#[must_use]
pub fn is_default_fund_account(user: User) -> bool {
    user == default_fund_account()
}

type Prices = (
    BTreeMap<AssetId, CollateralAssetConfig>,
    BTreeMap<AssetId, AssetMetrics>,
);

fn prices() -> Prices {
    (
        COLLATERAL_ASSETS.with(|configs| configs.borrow().clone()),
        ASSET_METRICS.with(|metrics| metrics.borrow().clone()),
    )
}

fn account_of(user: User) -> Option<AccountState> {
    ACCOUNT_STATES.with(|accounts| accounts.borrow().get(&user).cloned())
}

/// The fund's equity in `domain` above what its own positions reserve; negative when it carries
/// a deficit.
fn fund_excess(
    fund: &AccountState,
    domain: BalanceDomain,
    (configs, metrics): &Prices,
) -> Result<i128, AmountOverflow> {
    sub_signed(
        fund.calculate_raw_equity_i128(domain, configs, metrics)?,
        signed(fund.get_reserved_margin_usd(domain))?,
    )
}

/// The default fund of one balance domain, in USD base units.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FundReading {
    /// What the fund can pay: the equity of its account above what its positions reserve.
    pub balance_usd: u128,
    /// What the fund carries of losses nobody else could pay; fee income repays it first.
    pub deficit_usd: u128,
    /// The protocol tranche, consumed before the fund.
    pub tranche_usd: u128,
    /// The Cover 2 target, or `None` while it has no answer.
    pub target_usd: Option<u128>,
}

/// Reads the default fund of `domain`.
///
/// # Errors
/// [`AmountOverflow`] when the equity of the fund's account does not fit.
pub fn fund_reading(domain: BalanceDomain) -> Result<FundReading, AmountOverflow> {
    let fund = account_of(default_fund_account())
        .unwrap_or_else(|| AccountState::new(default_fund_account()));
    let excess = fund_excess(&fund, domain, &prices())?;
    let (tranche_usd, target_usd) = RISK_STATE.with(|state| {
        let state = state.borrow();
        (
            state.protocol_tranche(domain),
            state.default_fund_target(domain),
        )
    });
    Ok(FundReading {
        balance_usd: excess.max(0).unsigned_abs(),
        deficit_usd: excess.min(0).unsigned_abs(),
        tranche_usd,
        target_usd,
    })
}

fn write_fund_cash(domain: BalanceDomain, cash_usd: i128) {
    ACCOUNT_STATES.with(|accounts| {
        accounts
            .borrow_mut()
            .entry(default_fund_account())
            .or_insert_with(|| AccountState::new(default_fund_account()))
            .set_cash_balance_usd(domain, cash_usd);
    });
}

fn fund_cash(domain: BalanceDomain) -> i128 {
    account_of(default_fund_account()).map_or(0, |fund| fund.get_cash_balance_usd(domain))
}

/// What a fee leaves the fund, the tranche and the Treasury with: computed by
/// [`plan_fee_credit`], written by [`FeeCredit::write`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FeeCredit {
    domain: BalanceDomain,
    fund_cash_usd: i128,
    tranche_usd: u128,
    treasury_usd: u128,
}

/// Shares `fee_usd`, charged in `domain`, between the default fund, the protocol tranche and the
/// Treasury ([`split_fee`]). Nothing is written.
///
/// # Errors
/// [`AmountOverflow`] when a balance with its part of the fee does not fit.
pub fn plan_fee_credit(domain: BalanceDomain, fee_usd: u128) -> Result<FeeCredit, AmountOverflow> {
    let reading = fund_reading(domain)?;
    let params = RISK_STATE.with(|state| state.borrow().default_fund_params());
    let split = split_fee(
        &params,
        fee_usd,
        reading.balance_usd,
        reading.tranche_usd,
        reading.target_usd,
    )?;
    let treasury = TREASURY.with(|treasury| {
        treasury
            .borrow()
            .get(&get_internal_asset_id())
            .copied()
            .unwrap_or(0)
    });
    Ok(FeeCredit {
        domain,
        fund_cash_usd: add_signed(fund_cash(domain), signed(split.fund_usd)?)?,
        tranche_usd: split.tranche_after_usd,
        treasury_usd: add(treasury, split.treasury_usd)?,
    })
}

impl FeeCredit {
    /// Writes the three balances. Call it in the message that planned it, with nothing that
    /// moves them in between.
    pub fn write(self) {
        write_fund_cash(self.domain, self.fund_cash_usd);
        RISK_STATE.with(|state| {
            state
                .borrow_mut()
                .set_protocol_tranche(self.domain, self.tranche_usd);
        });
        TREASURY.with(|treasury| {
            treasury
                .borrow_mut()
                .insert(get_internal_asset_id(), self.treasury_usd);
        });
    }
}

/// Why a contribution to the default fund was refused.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub enum ContributionError {
    /// The amount is zero.
    ZeroAmount,
    /// The balance domain moves no cash, so it has no default fund.
    DomainWithoutFund(BalanceDomain),
    /// The contributor's equity after the contribution would not cover its reserved margin.
    InsufficientExcessMargin { available: u128, requested: u128 },
    /// A balance with the contribution does not fit.
    MathOverflow,
}

impl From<AmountOverflow> for ContributionError {
    fn from(_: AmountOverflow) -> Self {
        Self::MathOverflow
    }
}

/// Moves `amount_usd` of `user`'s cash in `domain` to the default fund, one way. Checked like a
/// withdrawal: the equity left must cover the reserved margin.
///
/// # Errors
/// See [`ContributionError`]; nothing changes on an error.
pub fn contribute(
    user: User,
    domain: BalanceDomain,
    amount_usd: u128,
    now_ns: u64,
) -> Result<(), ContributionError> {
    if amount_usd == 0 {
        return Err(ContributionError::ZeroAmount);
    }
    if domain == BalanceDomain::Social {
        return Err(ContributionError::DomainWithoutFund(domain));
    }
    let (configs, metrics) = prices();
    let account = account_of(user).unwrap_or_else(|| AccountState::new(user));
    let available = account.get_available_margin_usd(domain, &configs, &metrics)?;
    if available < signed(amount_usd)? {
        return Err(ContributionError::InsufficientExcessMargin {
            available: available.max(0).unsigned_abs(),
            requested: amount_usd,
        });
    }
    let cash_usd = sub_signed(account.get_cash_balance_usd(domain), signed(amount_usd)?)?;
    let fund_cash_usd = add_signed(fund_cash(domain), signed(amount_usd)?)?;

    ACCOUNT_STATES.with(|accounts| {
        accounts
            .borrow_mut()
            .entry(user)
            .or_insert_with(|| AccountState::new(user))
            .set_cash_balance_usd(domain, cash_usd);
    });
    write_fund_cash(domain, fund_cash_usd);
    RISK_STATE.with(|state| {
        state.borrow_mut().audit(
            user.principal(),
            now_ns,
            format!("contributed {amount_usd} USD base units to the default fund of {domain:?}"),
        );
    });
    Ok(())
}

/// Whether `user` still holds a position in `domain`. A position on a series the clearing does
/// not know counts as one, since its balance domain cannot be read.
fn holds_position(user: User, domain: BalanceDomain) -> bool {
    POSITIONS.with(|positions| {
        SERIES.with(|series| {
            let series = series.borrow();
            positions
                .borrow()
                .range((user, SeriesId::from(String::new()), None)..)
                .take_while(|((owner, _, _), _)| *owner == user)
                .filter(|(_, position)| position.net_qty != 0 || position.reserved_margin_usd != 0)
                .any(|((_, series_id, _), _)| {
                    series
                        .get(series_id)
                        .is_none_or(|held| held.balance_domain == domain)
                })
        })
    })
}

/// The balance domain of the series an event was recorded under: from its settlement plan once
/// it settled, from the series before.
fn event_domain(series_id: &SeriesId) -> Option<BalanceDomain> {
    SETTLEMENT_PLANS
        .with(|plans| {
            plans
                .borrow()
                .get(series_id)
                .map(|plan| plan.balance_domain)
        })
        .or_else(|| {
            SERIES.with(|series| {
                series
                    .borrow()
                    .get(series_id)
                    .map(|series| series.balance_domain)
            })
        })
}

/// The accounts that were profitable in `domain` on the UTC day of `now_ns`, with their profit:
/// the cash their events of that day carry ([`EventType::carries_cash`]), when it adds up to
/// more than zero. A profit counts up to the account's equity in the domain, so a share of a
/// loss is paid out of equity the account has and never leaves it negative: an account that is
/// itself under water shares nothing. `excluded` accounts and accounts that no longer exist are
/// left out.
fn day_profits(
    domain: BalanceDomain,
    now_ns: u64,
    excluded: &[User],
    (configs, metrics): &Prices,
) -> Result<Vec<(User, u128)>, AmountOverflow> {
    let day_start = now_ns - now_ns % DAY_NS;
    let mut domains: BTreeMap<SeriesId, Option<BalanceDomain>> = BTreeMap::new();
    let mut cash: BTreeMap<User, i128> = BTreeMap::new();
    EVENTS.with(|events| {
        for event in events.borrow().iter() {
            if !event.event_type.carries_cash()
                || event.timestamp < day_start
                || event.timestamp - day_start >= DAY_NS
            {
                continue;
            }
            let event_domain = *domains
                .entry(event.series_id.clone())
                .or_insert_with(|| event_domain(&event.series_id));
            if event_domain == Some(domain) {
                let total = cash.entry(event.user).or_default();
                *total = add_signed(*total, event.qty)?;
            }
        }
        Ok::<(), AmountOverflow>(())
    })?;
    ACCOUNT_STATES.with(|accounts| {
        let accounts = accounts.borrow();
        let mut profits = Vec::new();
        for (user, profit) in cash {
            let Some(account) = accounts.get(&user).filter(|_| !excluded.contains(&user)) else {
                continue;
            };
            let equity = account.calculate_raw_equity_i128(domain, configs, metrics)?;
            let payable = profit.min(equity);
            if payable > 0 {
                profits.push((user, payable.unsigned_abs()));
            }
        }
        Ok(profits)
    })
}

/// What [`resolve_default`] did with an account.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Resolution {
    /// Its equity in the domain is not negative: nothing to cover.
    NotInDefault,
    /// Its equity is negative and it still holds a position in the domain: the positions are
    /// closed first.
    HoldsPositions,
    /// It went through the waterfall and ends flat, with no collateral and no debt.
    Covered(WaterfallRecord),
}

fn next_event_id() -> u64 {
    NEXT_EVENT_ID.with(|id| {
        let mut id = id.borrow_mut();
        let current = *id;
        *id += 1;
        current
    })
}

/// Takes `user` through the default waterfall in `domain` when its equity there is negative and
/// it holds no position there.
///
/// 1. Its resting orders in the domain are cancelled.
/// 2. Its collateral moves to the fund's account, which pays its value after the haircut into the
///    account's cash.
/// 3. What is still missing is paid by the protocol tranche, then by the fund out of what it holds,
///    then by the accounts profitable on the day, and the rest is the fund's deficit
///    ([`cover_shortfall`]).
///
/// Every figure is computed before anything is written. The pass is recorded
/// ([`WaterfallRecord`]) and shows in the history of the account (`DefaultCovered`) and of each
/// account that shared the loss (`LossShared`). Running it again finds the account at zero and
/// does nothing.
///
/// # Errors
/// [`AmountOverflow`] when a figure does not fit; nothing changes.
pub fn resolve_default(
    user: User,
    domain: BalanceDomain,
    cause: &WaterfallCause,
    now_ns: u64,
) -> Result<Resolution, AmountOverflow> {
    let fund_user = default_fund_account();
    if domain == BalanceDomain::Social || user == fund_user {
        return Ok(Resolution::NotInDefault);
    }
    let Some(account) = account_of(user) else {
        return Ok(Resolution::NotInDefault);
    };
    let prices = prices();
    let (configs, metrics) = &prices;
    let equity = account.calculate_raw_equity_i128(domain, configs, metrics)?;
    if equity >= 0 {
        return Ok(Resolution::NotInDefault);
    }
    if holds_position(user, domain) {
        return Ok(Resolution::HoldsPositions);
    }

    // The collateral that counts in equity, with its value after the haircut.
    let mut seized = Vec::new();
    for (asset_id, balance) in account.balances.get(&domain).into_iter().flatten() {
        let (Some(config), Some(metric)) = (configs.get(asset_id), metrics.get(asset_id)) else {
            continue;
        };
        if config.is_enabled {
            let value = collateral_value(*balance, config, metric)?.usd;
            seized.push((asset_id.clone(), *balance, value));
        }
    }
    let collateral_usd = sum(seized.iter().map(|(_, _, value)| *value))?;
    let shortfall_usd = equity.unsigned_abs();

    let fund = account_of(fund_user).unwrap_or_else(|| AccountState::new(fund_user));
    let fund_available = fund_excess(&fund, domain, &prices)?.max(0).unsigned_abs();
    let tranche = RISK_STATE.with(|state| state.borrow().protocol_tranche(domain));
    let profits = if shortfall_usd > add(tranche, fund_available)? {
        day_profits(domain, now_ns, &[user, fund_user], &prices)?
    } else {
        Vec::new()
    };
    let cover = cover_shortfall(shortfall_usd, tranche, fund_available, &profits)?;

    // What every balance becomes.
    let fund_cash_usd = sub_signed(
        fund.get_cash_balance_usd(domain),
        signed(sum([collateral_usd, cover.fund_usd, cover.deficit_usd])?)?,
    )?;
    let fund_balances = seized
        .iter()
        .map(|(asset_id, balance, _)| {
            Ok((
                asset_id.clone(),
                add(fund.get_balance(domain, asset_id), *balance)?,
            ))
        })
        .collect::<Result<Vec<_>, AmountOverflow>>()?;
    let sharers = cover
        .shared
        .iter()
        .map(|share| {
            let cash = account_of(share.account).map_or(0, |a| a.get_cash_balance_usd(domain));
            Ok((share.account, sub_signed(cash, signed(share.usd)?)?))
        })
        .collect::<Result<Vec<_>, AmountOverflow>>()?;
    let covered_usd = signed(shortfall_usd)?;
    let shared_usd = cover
        .shared
        .iter()
        .map(|share| Ok((share.account, sub_signed(0, signed(share.usd)?)?)))
        .collect::<Result<Vec<_>, AmountOverflow>>()?;

    // Nothing below can fail.
    cancel_resting_orders(|order| order.creator == user && order.balance_domain == domain);
    ACCOUNT_STATES.with(|accounts| {
        let mut accounts = accounts.borrow_mut();
        if let Some(account) = accounts.get_mut(&user) {
            for (asset_id, _, _) in &seized {
                account.set_balance(domain, asset_id.clone(), 0);
            }
            account.set_cash_balance_usd(domain, 0);
        }
        let fund = accounts
            .entry(fund_user)
            .or_insert_with(|| AccountState::new(fund_user));
        for (asset_id, balance) in fund_balances {
            fund.set_balance(domain, asset_id, balance);
        }
        fund.set_cash_balance_usd(domain, fund_cash_usd);
        for (sharer, cash_usd) in sharers {
            if let Some(account) = accounts.get_mut(&sharer) {
                account.set_cash_balance_usd(domain, cash_usd);
            }
        }
    });
    let record = RISK_STATE.with(|state| {
        let mut state = state.borrow_mut();
        state.set_protocol_tranche(domain, tranche - cover.tranche_usd);
        state.record_waterfall(WaterfallRecord {
            id: 0,
            time_ns: now_ns,
            account: user,
            domain,
            cause: cause.clone(),
            collateral_usd,
            shortfall_usd,
            tranche_usd: cover.tranche_usd,
            fund_usd: cover.fund_usd,
            shared: cover.shared,
            deficit_usd: cover.deficit_usd,
        })
    });
    let event = |user, qty, event_type| Event {
        event_id: next_event_id(),
        clearing_id: canister_id(),
        series_id: cause.series_id().clone(),
        user,
        qty,
        price: Price::new(1, 0),
        event_type,
        timestamp: now_ns,
    };
    EVENTS.with(|events| {
        let mut events = events.borrow_mut();
        events.push(event(user, covered_usd, EventType::DefaultCovered));
        for (sharer, qty) in shared_usd {
            events.push(event(sharer, qty, EventType::LossShared));
        }
    });
    Ok(Resolution::Covered(record))
}

#[cfg(test)]
pub(crate) mod tests {
    use candid::Principal;
    use shared::{
        constants::DAY_NS,
        types::{
            Asset, AssetMetrics, BalanceDomain, CollateralAssetConfig, DecimalValue, PayoffType,
            Price, Series, SeriesId, SettlementInput,
        },
    };

    use super::{
        contribute, default_fund_account, fund_reading, is_default_fund_account, plan_fee_credit,
        resolve_default, ContributionError, FundReading, Resolution,
    };
    use crate::{
        api::trade::errors::TradeError,
        memory::{
            ACCOUNT_STATES, ASSET_METRICS, COLLATERAL_ASSETS, EVENTS, LIMIT_ORDERS, POSITIONS,
            RISK_STATE, SERIES, SETTLEMENT_PLANS, TREASURY,
        },
        risk::{
            default_fund::{LossShare, WaterfallCause, WaterfallRecord},
            marks::tests::series,
            state::RiskState,
        },
        trade::{novation::validate_legs, service::execute_trade_impl, types::ExecuteTradeParams},
        types::{
            event::{Event, EventType},
            margin::{AccountState, Position},
            novation::{TransferLeg, TransferRejection},
            plans::{PlanStatus, SettlementPlan},
            trade::{LimitOrder, OrderId, Side, TradeId},
            user::User,
        },
        utils::vusd::get_internal_asset_id,
    };

    const DOMAIN: BalanceDomain = BalanceDomain::Settlement;
    pub(crate) const ICP: &str = "ICP";
    /// One ICP, in its base units.
    pub(crate) const ONE_ICP: u128 = 100_000_000;
    const NOW: u64 = 1_700_000_000_000_000_000;

    fn user(id: u8) -> User {
        User(Principal::from_slice(&[id]))
    }

    /// Lists ICP as collateral at `price_usd` whole dollars, with a 10% haircut.
    pub(crate) fn list_icp(price_usd: u128) {
        COLLATERAL_ASSETS.with(|configs| {
            configs.borrow_mut().insert(
                ICP.to_owned(),
                CollateralAssetConfig {
                    asset_id: ICP.to_owned(),
                    asset: Asset::Icrc(Principal::from_slice(&[9])),
                    symbol: ICP.to_owned(),
                    decimals: 8,
                    is_enabled: true,
                    oracle_id: None,
                    allowed_balance_domains: vec![DOMAIN],
                },
            );
        });
        ASSET_METRICS.with(|metrics| {
            metrics.borrow_mut().insert(
                ICP.to_owned(),
                AssetMetrics {
                    price_usd: DecimalValue::new(price_usd, 0),
                    haircut_bps: 1_000,
                    latest_transfer_fee: None,
                    insurance_fee_ratio: None,
                    protocol_fee_ratio: None,
                    last_updated_ns: None,
                },
            );
        });
    }

    /// Empties everything the waterfall reads or writes.
    pub(crate) fn reset() {
        ACCOUNT_STATES.with(|accounts| accounts.borrow_mut().clear());
        POSITIONS.with(|positions| positions.borrow_mut().clear());
        LIMIT_ORDERS.with(|orders| orders.borrow_mut().clear());
        EVENTS.with(|events| events.borrow_mut().clear());
        SERIES.with(|all| all.borrow_mut().clear());
        SETTLEMENT_PLANS.with(|plans| plans.borrow_mut().clear());
        TREASURY.with(|treasury| treasury.borrow_mut().clear());
        COLLATERAL_ASSETS.with(|configs| configs.borrow_mut().clear());
        ASSET_METRICS.with(|metrics| metrics.borrow_mut().clear());
        RISK_STATE.with(|state| *state.borrow_mut() = RiskState::default());
    }

    pub(crate) fn set_account(user: User, cash_usd: i128, icp: u128) {
        let mut account = AccountState::new(user);
        account.set_cash_balance_usd(DOMAIN, cash_usd);
        account.set_balance(DOMAIN, ICP.to_owned(), icp);
        ACCOUNT_STATES.with(|accounts| accounts.borrow_mut().insert(user, account));
    }

    pub(crate) fn cash(user: User) -> i128 {
        ACCOUNT_STATES.with(|accounts| {
            accounts
                .borrow()
                .get(&user)
                .map_or(0, |account| account.get_cash_balance_usd(DOMAIN))
        })
    }

    pub(crate) fn icp(user: User) -> u128 {
        ACCOUNT_STATES.with(|accounts| {
            accounts
                .borrow()
                .get(&user)
                .map_or(0, |account| account.get_balance(DOMAIN, &ICP.to_owned()))
        })
    }

    pub(crate) fn set_tranche(usd: u128) {
        RISK_STATE.with(|state| state.borrow_mut().set_protocol_tranche(DOMAIN, usd));
    }

    pub(crate) fn tranche() -> u128 {
        RISK_STATE.with(|state| state.borrow().protocol_tranche(DOMAIN))
    }

    fn settled_plan(series_id: &str, domain: BalanceDomain) {
        let series_id = SeriesId::from(series_id.to_owned());
        SETTLEMENT_PLANS.with(|plans| {
            plans.borrow_mut().insert(
                series_id.clone(),
                SettlementPlan {
                    series_id,
                    settlement: SettlementInput::Price(Price::new(1, 0)),
                    oracle_source: "oracle".to_owned(),
                    fee_usd: 0,
                    insurance_fee_usd: 0,
                    positions: vec![],
                    accounting_cursor: 0,
                    accounting_applied: true,
                    status: PlanStatus::Finalised,
                    idempotency_ns: 0.into(),
                    balance_domain: domain,
                    defaults_cursor: None,
                    fees_credited: None,
                },
            );
        });
    }

    fn cash_event(user: User, series_id: &str, qty: i128, event_type: EventType, timestamp: u64) {
        EVENTS.with(|events| {
            events.borrow_mut().push(Event {
                event_id: 0,
                clearing_id: Principal::anonymous(),
                series_id: series_id.to_owned().into(),
                user,
                qty,
                price: Price::new(1, 0),
                event_type,
                timestamp,
            });
        });
    }

    fn cause() -> WaterfallCause {
        WaterfallCause::Settlement("settled".to_owned().into())
    }

    fn resolve(user: User) -> Resolution {
        resolve_default(user, DOMAIN, &cause(), NOW).unwrap()
    }

    fn hold(user: User, series_id: &str, net_qty: i128, reserved_margin_usd: u128) {
        let series_id = SeriesId::from(series_id.to_owned());
        POSITIONS.with(|positions| {
            positions.borrow_mut().insert(
                (user, series_id.clone(), None),
                Position {
                    user,
                    series_id,
                    outcome_id: None,
                    net_qty,
                    reserved_margin_usd,
                },
            );
        });
    }

    /// What the accounts, the tranche and the Treasury hold together: the waterfall moves it
    /// and never changes it.
    fn total_cash() -> i128 {
        let accounts: i128 = ACCOUNT_STATES.with(|accounts| {
            accounts
                .borrow()
                .values()
                .map(|account| account.get_cash_balance_usd(DOMAIN))
                .sum()
        });
        let treasury: u128 = TREASURY.with(|treasury| treasury.borrow().values().sum());
        accounts + tranche().cast_signed() + treasury.cast_signed()
    }

    /// An account in default, a fund, a tranche and two accounts profitable on the day.
    ///
    /// The loser holds 5 ICP, which at 10 USD less the 10% haircut count for 45 USD, against a
    /// debt of 100 USD: a shortfall of 55 USD. The tranche holds 10 and the fund 30, so 15 are
    /// left to share over the profits of the day, 20 USD and 6 USD (10 less a loss already
    /// shared of 4): 15 x 20 / 26 = 11.5384 and 15 x 6 / 26 = 3.4615, each rounded down, which
    /// leaves 0.0001 to the fund's deficit. An event of the day before, one in another balance
    /// domain and one of a kind that carries no cash do not count.
    fn scene() -> (User, User, User) {
        reset();
        list_icp(10);
        let (loser, first, second) = (user(1), user(2), user(3));
        set_account(loser, -1_000_000, 5 * ONE_ICP);
        set_account(first, 500_000, 0);
        set_account(second, 100_000, 0);
        set_account(default_fund_account(), 300_000, 0);
        set_tranche(100_000);
        settled_plan("settled", DOMAIN);
        settled_plan("elsewhere", BalanceDomain::Playground);
        cash_event(first, "settled", 200_000, EventType::Settled, NOW);
        cash_event(second, "settled", 100_000, EventType::Redeemed, NOW);
        cash_event(second, "settled", -40_000, EventType::LossShared, NOW);
        cash_event(second, "settled", 900_000, EventType::Settled, NOW - DAY_NS);
        cash_event(second, "elsewhere", 900_000, EventType::Settled, NOW);
        cash_event(second, "settled", 900_000, EventType::Executed, NOW);
        (loser, first, second)
    }

    /// The events [`scene`] starts with.
    const SCENE_EVENTS: usize = 6;

    #[test]
    fn an_account_in_default_is_covered_layer_by_layer_and_recorded() {
        let (loser, first, second) = scene();

        let Resolution::Covered(record) = resolve(loser) else {
            panic!("the account is in default");
        };

        assert_eq!(
            record,
            WaterfallRecord {
                id: 0,
                time_ns: NOW,
                account: loser,
                domain: DOMAIN,
                cause: cause(),
                collateral_usd: 450_000,
                shortfall_usd: 550_000,
                tranche_usd: 100_000,
                fund_usd: 300_000,
                shared: vec![
                    LossShare {
                        account: first,
                        usd: 115_384,
                    },
                    LossShare {
                        account: second,
                        usd: 34_615,
                    },
                ],
                deficit_usd: 1,
            }
        );
        assert_eq!(
            RISK_STATE.with(|state| state.borrow().default_fund().records.clone()),
            [record]
        );
        let history: Vec<_> = EVENTS.with(|events| {
            events
                .borrow()
                .iter()
                .skip(SCENE_EVENTS)
                .map(|e| (e.user, e.qty, format!("{:?}", e.event_type)))
                .collect()
        });
        assert_eq!(
            history,
            [
                (loser, 550_000, "DefaultCovered".to_owned()),
                (first, -115_384, "LossShared".to_owned()),
                (second, -34_615, "LossShared".to_owned()),
            ]
        );
    }

    #[test]
    fn the_waterfall_moves_value_and_never_changes_it() {
        let (loser, first, second) = scene();
        let total = total_cash();

        resolve(loser);

        // The account ends flat: no collateral, no debt.
        assert_eq!((cash(loser), icp(loser)), (0, 0));
        assert_eq!(cash(first), 500_000 - 115_384);
        assert_eq!(cash(second), 100_000 - 34_615);
        assert_eq!(tranche(), 0);
        // The fund paid 45 for the collateral it now holds, the 30 it had, and carries 0.0001.
        assert_eq!(icp(default_fund_account()), 5 * ONE_ICP);
        assert_eq!(
            cash(default_fund_account()),
            300_000 - 450_000 - 300_000 - 1
        );
        assert_eq!(
            fund_reading(DOMAIN),
            Ok(FundReading {
                balance_usd: 0,
                deficit_usd: 1,
                tranche_usd: 0,
                target_usd: None,
            })
        );
        assert_eq!(total_cash(), total);
    }

    #[test]
    fn a_second_pass_finds_the_account_at_zero_and_changes_nothing() {
        let (loser, first, _) = scene();
        resolve(loser);
        let total = total_cash();
        let events = EVENTS.with(|events| events.borrow().len());

        assert_eq!(resolve(loser), Resolution::NotInDefault);

        assert_eq!(total_cash(), total);
        assert_eq!(cash(first), 500_000 - 115_384);
        assert_eq!(EVENTS.with(|events| events.borrow().len()), events);
        assert_eq!(
            RISK_STATE.with(|state| state.borrow().default_fund().records.len()),
            1
        );
    }

    #[test]
    fn a_share_is_paid_out_of_equity_the_account_has() {
        reset();
        list_icp(10);
        let (loser, under_water, thin, rich) = (user(1), user(2), user(3), user(5));
        set_account(loser, -100_000, 0);
        // Each was profitable on the day: 20, 10 and 6 USD. The first is itself under water,
        // the second holds 3 USD of equity, the third more than its profit.
        set_account(under_water, -50_000, 0);
        set_account(thin, 30_000, 0);
        set_account(rich, 500_000, 0);
        settled_plan("settled", DOMAIN);
        cash_event(under_water, "settled", 200_000, EventType::Settled, NOW);
        cash_event(thin, "settled", 100_000, EventType::Settled, NOW);
        cash_event(rich, "settled", 60_000, EventType::Settled, NOW);

        let Resolution::Covered(record) = resolve(loser) else {
            panic!("the account is in default");
        };

        // 10 USD to share over what can be paid, 3 and 6 USD: both pay it whole and 1 USD is
        // the fund's deficit. The account under water shares nothing and no payer ends
        // negative.
        assert_eq!(
            record.shared,
            [
                LossShare {
                    account: thin,
                    usd: 30_000,
                },
                LossShare {
                    account: rich,
                    usd: 60_000,
                },
            ]
        );
        assert_eq!(record.deficit_usd, 10_000);
        assert_eq!(cash(under_water), -50_000);
        assert_eq!(cash(thin), 0);
        assert_eq!(cash(rich), 440_000);

        // A second loss the same day, of 4.50 USD, with the thin account back at 2 USD.
        set_account(loser, -45_000, 0);
        set_account(thin, 20_000, 0);
        let Resolution::Covered(second) = resolve(loser) else {
            panic!("the account is in default");
        };
        // The profits of the day less the shares already paid: 10 - 3 = 7 USD, capped at the
        // 2 USD of equity, and 6 - 6 = 0 for the other.
        assert_eq!(
            second.shared,
            [LossShare {
                account: thin,
                usd: 20_000,
            }]
        );
        assert_eq!(second.deficit_usd, 25_000);
        assert_eq!(cash(thin), 0);
    }

    #[test]
    fn the_tranche_and_the_fund_cover_a_shortfall_without_reading_the_day() {
        reset();
        list_icp(10);
        let (loser, winner) = (user(1), user(2));
        set_account(loser, -200_000, 0);
        set_account(winner, 900_000, 0);
        set_account(default_fund_account(), 500_000, 0);
        set_tranche(50_000);
        settled_plan("settled", DOMAIN);
        cash_event(winner, "settled", 900_000, EventType::Settled, NOW);

        let Resolution::Covered(record) = resolve(loser) else {
            panic!("the account is in default");
        };

        assert_eq!((record.collateral_usd, record.shortfall_usd), (0, 200_000));
        assert_eq!((record.tranche_usd, record.fund_usd), (50_000, 150_000));
        assert!(record.shared.is_empty());
        assert_eq!(record.deficit_usd, 0);
        assert_eq!(cash(winner), 900_000);
        assert_eq!(cash(default_fund_account()), 350_000);
        assert_eq!(fund_reading(DOMAIN).unwrap().balance_usd, 350_000);
    }

    #[test]
    fn an_account_that_still_holds_a_position_in_the_domain_is_left() {
        reset();
        list_icp(10);
        let loser = user(1);
        set_account(loser, -200_000, 0);
        set_account(default_fund_account(), 500_000, 0);
        let open = series("open", PayoffType::Linear, None, NOW + 1);

        // A position on a series the clearing does not know counts: its domain cannot be read.
        hold(loser, "open", 3, 0);
        assert_eq!(resolve(loser), Resolution::HoldsPositions);
        SERIES.with(|all| {
            all.borrow_mut()
                .insert(open.series_id.clone(), open.clone())
        });
        assert_eq!(resolve(loser), Resolution::HoldsPositions);
        assert_eq!(cash(loser), -200_000);

        // A position in another balance domain does not, and neither does an entry left at
        // zero.
        SERIES.with(|all| {
            all.borrow_mut().insert(
                open.series_id.clone(),
                Series {
                    balance_domain: BalanceDomain::Playground,
                    ..open
                },
            );
        });
        hold(loser, "closed", 0, 0);
        assert!(matches!(resolve(loser), Resolution::Covered(_)));
        assert_eq!(cash(loser), 0);
    }

    #[test]
    fn only_a_negative_account_that_is_not_the_fund_s_is_taken() {
        reset();
        list_icp(10);
        let (flat, backed) = (user(1), user(2));
        set_account(flat, 0, 0);
        // A debt of 40 USD backed by collateral that counts for 45.
        set_account(backed, -400_000, 5 * ONE_ICP);
        set_account(default_fund_account(), -700_000, 0);

        assert_eq!(resolve(flat), Resolution::NotInDefault);
        assert_eq!(resolve(backed), Resolution::NotInDefault);
        assert_eq!(resolve(user(7)), Resolution::NotInDefault);
        assert!(is_default_fund_account(default_fund_account()));
        assert_eq!(resolve(default_fund_account()), Resolution::NotInDefault);
        assert_eq!(
            resolve_default(backed, BalanceDomain::Social, &cause(), NOW),
            Ok(Resolution::NotInDefault)
        );
        assert_eq!((cash(backed), icp(backed)), (-400_000, 5 * ONE_ICP));
        assert!(RISK_STATE.with(|state| state.borrow().default_fund().records.is_empty()));
    }

    #[test]
    fn the_resting_orders_of_the_account_in_the_domain_are_cancelled() {
        reset();
        list_icp(10);
        let (loser, other) = (user(1), user(2));
        set_account(loser, -200_000, 0);
        set_account(other, 100_000, 0);
        let order = |id: &str, creator: User, balance_domain: BalanceDomain| LimitOrder {
            order_id: id.to_owned().into(),
            creator,
            series_id: "book".to_owned().into(),
            outcome_id: None,
            side: Side::Buy,
            qty: 1,
            price: Price::new(1, 0),
            blocked_margin_usd: 10_000,
            balance_domain,
            vetted_by_rules: None,
        };
        LIMIT_ORDERS.with(|orders| {
            let mut orders = orders.borrow_mut();
            for resting in [
                order("mine", loser, DOMAIN),
                order("mine-elsewhere", loser, BalanceDomain::Playground),
                order("theirs", other, DOMAIN),
            ] {
                orders.insert(resting.order_id.clone(), resting);
            }
        });
        ACCOUNT_STATES.with(|accounts| {
            accounts
                .borrow_mut()
                .get_mut(&loser)
                .unwrap()
                .set_reserved_margin_usd(DOMAIN, 10_000);
        });

        assert!(matches!(resolve(loser), Resolution::Covered(_)));

        let left: Vec<OrderId> =
            LIMIT_ORDERS.with(|orders| orders.borrow().keys().cloned().collect());
        assert_eq!(
            left,
            ["mine-elsewhere", "theirs"].map(|id| OrderId::from(id.to_owned()))
        );
        let reserved = ACCOUNT_STATES
            .with(|accounts| accounts.borrow()[&loser].get_reserved_margin_usd(DOMAIN));
        assert_eq!(reserved, 0);
    }

    #[test]
    fn a_fee_is_credited_to_the_fund_the_tranche_and_the_treasury() {
        reset();
        // No target yet: half to the fund, the protocol's half to the tranche.
        plan_fee_credit(DOMAIN, 1_001).unwrap().write();
        assert_eq!(cash(default_fund_account()), 500);
        assert_eq!(tranche(), 501);
        assert!(TREASURY.with(|treasury| treasury.borrow().values().all(|held| *held == 0)));

        // Target 5,000: the tranche's size is 500 and the fund with it is below target. Of a
        // fee of 100 the fund takes 50; the tranche gives the Treasury the 1 it holds above
        // its size and the protocol's 50.
        RISK_STATE.with(|state| {
            state
                .borrow_mut()
                .publish_default_fund_target(DOMAIN, Some(5_000));
        });
        plan_fee_credit(DOMAIN, 100).unwrap().write();
        assert_eq!(cash(default_fund_account()), 550);
        assert_eq!(tranche(), 500);
        let treasury = TREASURY.with(|treasury| treasury.borrow()[&get_internal_asset_id()]);
        assert_eq!(treasury, 51);

        // Above target the lower share applies: 20 of 100.
        set_account(default_fund_account(), 4_500, 0);
        plan_fee_credit(DOMAIN, 100).unwrap().write();
        assert_eq!(cash(default_fund_account()), 4_520);
        assert_eq!(tranche(), 500);
        let treasury = TREASURY.with(|treasury| treasury.borrow()[&get_internal_asset_id()]);
        assert_eq!(treasury, 131);

        // A fee in another balance domain goes to that domain's fund and tranche.
        plan_fee_credit(BalanceDomain::Playground, 10)
            .unwrap()
            .write();
        assert_eq!(cash(default_fund_account()), 4_520);
        assert_eq!(
            fund_reading(BalanceDomain::Playground).unwrap().balance_usd,
            5
        );
    }

    #[test]
    fn a_fee_repays_the_fund_s_deficit_first() {
        reset();
        set_account(default_fund_account(), -300, 0);
        assert_eq!(fund_reading(DOMAIN).unwrap().deficit_usd, 300);

        plan_fee_credit(DOMAIN, 1_000).unwrap().write();

        let reading = fund_reading(DOMAIN).unwrap();
        assert_eq!((reading.balance_usd, reading.deficit_usd), (200, 0));
    }

    #[test]
    fn a_contribution_is_checked_like_a_withdrawal_and_moves_one_way() {
        reset();
        list_icp(10);
        let (rich, backed) = (user(1), user(2));
        set_account(rich, 1_000_000, 0);
        ACCOUNT_STATES.with(|accounts| {
            accounts
                .borrow_mut()
                .get_mut(&rich)
                .unwrap()
                .set_reserved_margin_usd(DOMAIN, 300_000);
        });
        set_account(backed, 0, 5 * ONE_ICP);

        assert_eq!(
            contribute(rich, DOMAIN, 0, NOW),
            Err(ContributionError::ZeroAmount)
        );
        assert_eq!(
            contribute(rich, BalanceDomain::Social, 1, NOW),
            Err(ContributionError::DomainWithoutFund(BalanceDomain::Social))
        );
        assert_eq!(
            contribute(rich, DOMAIN, 700_001, NOW),
            Err(ContributionError::InsufficientExcessMargin {
                available: 700_000,
                requested: 700_001,
            })
        );
        assert_eq!(
            contribute(user(9), DOMAIN, 1, NOW),
            Err(ContributionError::InsufficientExcessMargin {
                available: 0,
                requested: 1,
            })
        );
        assert_eq!(cash(rich), 1_000_000);
        assert_eq!(cash(default_fund_account()), 0);

        // Exactly what is free goes through.
        assert_eq!(contribute(rich, DOMAIN, 700_000, NOW), Ok(()));
        assert_eq!(cash(rich), 300_000);
        assert_eq!(cash(default_fund_account()), 700_000);
        assert_eq!(
            contribute(rich, DOMAIN, 1, NOW),
            Err(ContributionError::InsufficientExcessMargin {
                available: 0,
                requested: 1,
            })
        );

        // An account holding only collateral ends with a debt that the collateral backs.
        assert_eq!(contribute(backed, DOMAIN, 450_000, NOW), Ok(()));
        assert_eq!((cash(backed), icp(backed)), (-450_000, 5 * ONE_ICP));
        assert_eq!(fund_reading(DOMAIN).unwrap().balance_usd, 1_150_000);
        assert_eq!(
            contribute(backed, DOMAIN, u128::MAX, NOW),
            Err(ContributionError::MathOverflow)
        );

        let audited = RISK_STATE.with(|state| state.borrow().audit.len());
        assert_eq!(audited, 2);
    }

    #[test]
    fn the_fund_s_account_is_refused_as_a_party_to_a_trade_and_to_a_transfer() {
        reset();
        let (fund, other) = (default_fund_account(), user(1));
        set_account(fund, 1_000_000, 0);
        set_account(other, 1_000_000, 0);
        let binary = series("binary", PayoffType::Binary, None, NOW + 1);

        for (buyer, seller) in [(fund, other), (other, fund)] {
            let refused = execute_trade_impl(
                &binary,
                ExecuteTradeParams {
                    trade_id: TradeId::from("trade".to_owned()),
                    series_id: binary.series_id.clone(),
                    outcome_id: None,
                    buyer,
                    seller,
                    qty: 1,
                    price: Price::new(5, 1),
                    buyer_unblock_amount: None,
                    seller_unblock_amount: None,
                },
            );
            assert!(matches!(refused, Err(TradeError::DefaultFundAccount)));
        }
        assert!(POSITIONS.with(|positions| positions.borrow().is_empty()));
        assert_eq!((cash(fund), cash(other)), (1_000_000, 1_000_000));

        let legs = [
            TransferLeg {
                user: other,
                qty: 1,
            },
            TransferLeg {
                user: fund,
                qty: -1,
            },
        ];
        assert_eq!(
            validate_legs(&legs),
            Err(TransferRejection::DefaultFundAccount)
        );
    }
}
