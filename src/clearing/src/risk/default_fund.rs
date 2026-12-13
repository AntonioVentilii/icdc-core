//! The default fund and the default waterfall (`docs/risk/margin-model.md`, section 10.5): the
//! parameters, what is kept per balance domain, and the two computations, how a fee is shared
//! and how a shortfall is covered. Both are pure: `crate::risk::waterfall` applies them to the
//! accounts.
//!
//! The fund of a balance domain is the cash of an account the clearing canister owns
//! (`crate::risk::waterfall::default_fund_account`), so nothing here holds its balance.

use std::{borrow::Cow, collections::BTreeMap};

use candid::{CandidType, Principal};
use serde::{Deserialize, Serialize};
use shared::types::{BalanceDomain, SeriesId};

use crate::{
    api::risk::errors::RiskError,
    risk::{
        fixed::{Fixed, SCALE},
        params::{DEFAULT_FUND_FEE_SHARE_BOUNDS, PROTOCOL_TRANCHE_RATIO_BOUNDS},
        state::{RiskChangeOutcome, RiskState},
        timelock::{ActionKey, TimelockedAction},
    },
    types::{errors::AmountOverflow, user::User},
    utils::amounts::{add, fraction, sum},
};

/// The balance domains that move cash, and so have a default fund, margin and liquidation.
pub const FUNDED_DOMAINS: [BalanceDomain; 3] = [
    BalanceDomain::Playground,
    BalanceDomain::Settlement,
    BalanceDomain::ViciXp,
];

/// How fees are shared with the default fund and how large the protocol tranche is.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct DefaultFundParams {
    /// Share of every fee paid to the fund while it is at or above its target.
    pub fee_share: Fixed,
    /// Share while it is below its target, or while the target has no answer. Never below
    /// `fee_share`.
    pub fee_share_below_target: Fixed,
    /// Size of the protocol tranche, as a fraction of the target.
    pub protocol_tranche_ratio: Fixed,
}

impl Default for DefaultFundParams {
    fn default() -> Self {
        Self {
            fee_share: Fixed::from_raw(200_000_000_000),
            fee_share_below_target: Fixed::from_raw(500_000_000_000),
            protocol_tranche_ratio: Fixed::from_raw(100_000_000_000),
        }
    }
}

impl DefaultFundParams {
    /// Checks every parameter against its bounds, and the two shares against each other.
    pub fn validate(&self) -> Result<(), RiskError> {
        DEFAULT_FUND_FEE_SHARE_BOUNDS.check("fee_share", self.fee_share)?;
        DEFAULT_FUND_FEE_SHARE_BOUNDS
            .check("fee_share_below_target", self.fee_share_below_target)?;
        PROTOCOL_TRANCHE_RATIO_BOUNDS
            .check("protocol_tranche_ratio", self.protocol_tranche_ratio)?;
        if self.fee_share_below_target < self.fee_share {
            return Err(RiskError::InvalidParameter {
                parameter: "fee_share_below_target".to_owned(),
                reason: "must not be below fee_share".to_owned(),
            });
        }
        Ok(())
    }

    /// Whether these parameters give the fund and the tranche at least what `current` gives
    /// them: nothing is lowered.
    #[must_use]
    pub fn raises(&self, current: &Self) -> bool {
        self.fee_share >= current.fee_share
            && self.fee_share_below_target >= current.fee_share_below_target
            && self.protocol_tranche_ratio >= current.protocol_tranche_ratio
    }
}

/// Why an account went through the waterfall.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub enum WaterfallCause {
    /// The settlement of this series left the account with negative equity and no position.
    Settlement(SeriesId),
    /// A liquidation step on this series closed the account's last position and left its
    /// equity negative.
    Liquidation(SeriesId),
    /// Re-margining found the account with negative equity and no position.
    Remargining,
}

impl WaterfallCause {
    /// The series the events of this waterfall are recorded under: none, an empty id, when
    /// re-margining found the account, since no series caused it.
    #[must_use]
    pub fn series_id(&self) -> SeriesId {
        match self {
            Self::Settlement(series_id) | Self::Liquidation(series_id) => series_id.clone(),
            Self::Remargining => SeriesId::from(String::new()),
        }
    }
}

/// What one account paid of a loss shared in the last step of the waterfall.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct LossShare {
    pub account: User,
    pub usd: u128,
}

/// One pass of an account through the waterfall: what each step paid, in USD base units. The
/// steps add up: `shortfall_usd = tranche_usd + fund_usd + sum(shared) + deficit_usd`.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct WaterfallRecord {
    pub id: u64,
    pub time_ns: u64,
    pub account: User,
    pub domain: BalanceDomain,
    pub cause: WaterfallCause,
    /// The account's collateral, at its value after the haircut, taken by the fund's account.
    pub collateral_usd: u128,
    /// What was left to cover once the collateral was counted.
    pub shortfall_usd: u128,
    /// Paid by the protocol tranche.
    pub tranche_usd: u128,
    /// Paid by the default fund out of what it held.
    pub fund_usd: u128,
    /// Paid by the accounts that were profitable on the day.
    pub shared: Vec<LossShare>,
    /// Carried by the default fund as a deficit, repaid by its income.
    pub deficit_usd: u128,
}

/// What the default fund keeps beside the cash of its account.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct DefaultFundState {
    /// The parameters in force; the defaults until a first change.
    pub params: Option<DefaultFundParams>,
    /// The protocol tranche of each balance domain, in USD base units.
    pub tranches: BTreeMap<BalanceDomain, u128>,
    /// The Cover 2 target of each balance domain that has one, in USD base units. A domain
    /// without an entry has no answer.
    pub targets: BTreeMap<BalanceDomain, u128>,
    /// Every pass of an account through the waterfall, oldest first.
    pub records: Vec<WaterfallRecord>,
}

/// How a fee is shared.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FeeSplit {
    /// To the default fund.
    pub fund_usd: u128,
    /// The protocol tranche after the fee.
    pub tranche_after_usd: u128,
    /// To the Treasury: the protocol's part the tranche has no room for, and what the tranche
    /// holds above its size.
    pub treasury_usd: u128,
}

fn share_of(amount: u128, share: Fixed) -> Result<u128, AmountOverflow> {
    let numerator = u128::try_from(share.raw()).map_err(|_| AmountOverflow)?;
    fraction(amount, numerator, SCALE.unsigned_abs())
}

/// Shares `fee_usd` between the default fund and the protocol.
///
/// The fund takes `fee_share` while `fund_usd + tranche_usd` is at or above `target_usd`, and
/// `fee_share_below_target` otherwise, rounded down. The protocol's part fills the tranche up to
/// `protocol_tranche_ratio x target_usd`, and the rest is the Treasury's, with whatever the
/// tranche holds above that size. A target with no answer means below target and a tranche that
/// is not full.
///
/// # Errors
/// [`AmountOverflow`] when a figure does not fit.
pub fn split_fee(
    params: &DefaultFundParams,
    fee_usd: u128,
    fund_usd: u128,
    tranche_usd: u128,
    target_usd: Option<u128>,
) -> Result<FeeSplit, AmountOverflow> {
    let Some(target) = target_usd else {
        let fund = share_of(fee_usd, params.fee_share_below_target)?;
        return Ok(FeeSplit {
            fund_usd: fund,
            tranche_after_usd: add(tranche_usd, fee_usd - fund)?,
            treasury_usd: 0,
        });
    };
    let share = if add(fund_usd, tranche_usd)? >= target {
        params.fee_share
    } else {
        params.fee_share_below_target
    };
    let fund = share_of(fee_usd, share)?;
    let tranche_size = share_of(target, params.protocol_tranche_ratio)?;
    let tranche_after = add(tranche_usd, fee_usd - fund)?.min(tranche_size);
    Ok(FeeSplit {
        fund_usd: fund,
        tranche_after_usd: tranche_after,
        treasury_usd: add(tranche_usd, fee_usd - fund)? - tranche_after,
    })
}

/// How a shortfall is covered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cover {
    pub tranche_usd: u128,
    pub fund_usd: u128,
    pub shared: Vec<LossShare>,
    pub deficit_usd: u128,
}

/// Covers `shortfall_usd` in the order of the waterfall: the protocol tranche, the default fund
/// up to `fund_available_usd`, then the accounts of `profits` (an account and its profit of the
/// day) in proportion to their profit, each share rounded down and never above the profit. What
/// is left is the fund's deficit.
///
/// # Errors
/// [`AmountOverflow`] when the profits do not add up within the integer range.
pub fn cover_shortfall(
    shortfall_usd: u128,
    tranche_available_usd: u128,
    fund_available_usd: u128,
    profits: &[(User, u128)],
) -> Result<Cover, AmountOverflow> {
    let tranche = shortfall_usd.min(tranche_available_usd);
    let fund = (shortfall_usd - tranche).min(fund_available_usd);
    let to_share = shortfall_usd - tranche - fund;
    let total_profit = sum(profits.iter().map(|(_, profit)| *profit))?;
    let mut shared = Vec::new();
    if to_share > 0 && total_profit > 0 {
        for (account, profit) in profits {
            let usd = if to_share >= total_profit {
                *profit
            } else {
                fraction(to_share, *profit, total_profit)?
            };
            if usd > 0 {
                shared.push(LossShare {
                    account: *account,
                    usd,
                });
            }
        }
    }
    let paid = sum(shared.iter().map(|share| share.usd))?;
    Ok(Cover {
        tranche_usd: tranche,
        fund_usd: fund,
        shared,
        deficit_usd: to_share - paid,
    })
}

fn no_longer_valid(reason: impl Into<String>) -> RiskError {
    RiskError::ActionNoLongerValid(reason.into())
}

impl RiskState {
    /// What the default fund keeps; empty until something is written.
    #[must_use]
    pub fn default_fund(&self) -> Cow<'_, DefaultFundState> {
        self.default_fund
            .as_ref()
            .map_or_else(|| Cow::Owned(DefaultFundState::default()), Cow::Borrowed)
    }

    pub(super) fn default_fund_mut(&mut self) -> &mut DefaultFundState {
        self.default_fund
            .get_or_insert_with(DefaultFundState::default)
    }

    /// The parameters of the default fund in force.
    #[must_use]
    pub fn default_fund_params(&self) -> DefaultFundParams {
        self.default_fund().params.clone().unwrap_or_default()
    }

    /// The protocol tranche of `domain`, in USD base units.
    #[must_use]
    pub fn protocol_tranche(&self, domain: BalanceDomain) -> u128 {
        self.default_fund()
            .tranches
            .get(&domain)
            .copied()
            .unwrap_or(0)
    }

    /// The Cover 2 target of `domain`, or `None` while it has no answer.
    #[must_use]
    pub fn default_fund_target(&self, domain: BalanceDomain) -> Option<u128> {
        self.default_fund().targets.get(&domain).copied()
    }

    /// Publishes the Cover 2 target of `domain`, or takes it down when it has no answer.
    pub fn publish_default_fund_target(&mut self, domain: BalanceDomain, target_usd: Option<u128>) {
        let targets = &mut self.default_fund_mut().targets;
        match target_usd {
            Some(target) => targets.insert(domain, target),
            None => targets.remove(&domain),
        };
    }

    /// Writes the protocol tranche of `domain`.
    pub fn set_protocol_tranche(&mut self, domain: BalanceDomain, tranche_usd: u128) {
        let tranches = &mut self.default_fund_mut().tranches;
        if tranche_usd == 0 {
            tranches.remove(&domain);
        } else {
            tranches.insert(domain, tranche_usd);
        }
    }

    /// Appends a pass through the waterfall and returns it with its id.
    pub fn record_waterfall(&mut self, mut record: WaterfallRecord) -> WaterfallRecord {
        let records = &mut self.default_fund_mut().records;
        record.id = u64::try_from(records.len()).unwrap_or(u64::MAX);
        records.push(record.clone());
        record
    }

    /// Sets the parameters of the default fund. A change that lowers none of them applies at
    /// once; any other waits behind the timelock.
    pub fn set_default_fund_params(
        &mut self,
        params: DefaultFundParams,
        caller: Principal,
        now_ns: u64,
    ) -> Result<RiskChangeOutcome, RiskError> {
        params.validate()?;
        let current = self.default_fund_params();
        if params == current {
            return Ok(RiskChangeOutcome::Applied);
        }
        if params.raises(&current) {
            self.audit(
                caller,
                now_ns,
                format!("raised the default fund parameters from {current:?} to {params:?}"),
            );
            self.withdraw_pending(
                &ActionKey::DefaultFundParams,
                "superseded by a raise",
                caller,
                now_ns,
            );
            self.default_fund_mut().params = Some(params);
            return Ok(RiskChangeOutcome::Applied);
        }
        let pending = self.propose(
            TimelockedAction::ChangeDefaultFundParams {
                from: current,
                to: params,
            },
            caller,
            now_ns,
        )?;
        Ok(Self::pending_outcome(&pending))
    }

    /// Executes a pending change of the default fund's parameters.
    pub(super) fn apply_default_fund_params_change(
        &mut self,
        from: &DefaultFundParams,
        to: &DefaultFundParams,
    ) -> Result<(), RiskError> {
        to.validate()?;
        if &self.default_fund_params() != from {
            return Err(no_longer_valid(
                "the default fund parameters changed after the proposal",
            ));
        }
        self.default_fund_mut().params = Some(to.clone());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use candid::{decode_one, encode_one, CandidType, Principal};
    use shared::types::BalanceDomain;

    use super::{cover_shortfall, split_fee, Cover, DefaultFundParams, FeeSplit, LossShare};
    use crate::{
        api::risk::errors::RiskError,
        risk::{
            calendar::CalendarEvent,
            fixed::Fixed,
            history::{HistoryUpload, PriceHistory},
            index::PriceState,
            marks::{
                tests::{admin, not_controller, state},
                MarkState,
            },
            params::{GlobalRiskParams, UnderlyingRiskParams},
            state::{RiskAuditEntry, RiskChangeOutcome, RiskState},
            stress::StressState,
            timelock::{PendingAction, TimelockedAction},
        },
        types::{errors::AmountOverflow, user::User},
    };

    fn percent(n: i128) -> Fixed {
        Fixed::from_raw(n * 10_000_000_000)
    }

    fn user(id: u8) -> User {
        User(Principal::from_slice(&[id]))
    }

    fn params(share: i128, below: i128, tranche: i128) -> DefaultFundParams {
        DefaultFundParams {
            fee_share: percent(share),
            fee_share_below_target: percent(below),
            protocol_tranche_ratio: percent(tranche),
        }
    }

    #[test]
    fn the_defaults_are_the_design_s_and_within_bounds() {
        let defaults = DefaultFundParams::default();
        assert_eq!(defaults, params(20, 50, 10));
        defaults.validate().unwrap();
    }

    #[test]
    fn a_fee_is_shared_by_the_lower_share_at_or_above_target() {
        // Fee 1,000. Target 10,000, tranche size 10% = 1,000 and full. Fund 9,000 + tranche
        // 1,000 = target: 20% to the fund, 800 to the Treasury.
        assert_eq!(
            split_fee(&params(20, 50, 10), 1_000, 9_000, 1_000, Some(10_000)),
            Ok(FeeSplit {
                fund_usd: 200,
                tranche_after_usd: 1_000,
                treasury_usd: 800,
            })
        );
    }

    #[test]
    fn a_fee_is_shared_by_the_higher_share_below_target_and_fills_the_tranche_first() {
        // Fund 8,999 + tranche 400 < 10,000: 50% to the fund. The protocol's 500 fill the
        // tranche; it stays below its size of 1,000, so nothing reaches the Treasury.
        assert_eq!(
            split_fee(&params(20, 50, 10), 1_000, 8_999, 400, Some(10_000)),
            Ok(FeeSplit {
                fund_usd: 500,
                tranche_after_usd: 900,
                treasury_usd: 0,
            })
        );
        // With 700 already there, 300 fill it and 200 go to the Treasury.
        assert_eq!(
            split_fee(&params(20, 50, 10), 1_000, 0, 700, Some(10_000)),
            Ok(FeeSplit {
                fund_usd: 500,
                tranche_after_usd: 1_000,
                treasury_usd: 200,
            })
        );
    }

    #[test]
    fn a_tranche_above_its_size_gives_the_excess_to_the_treasury() {
        // The target fell to 5,000: the tranche's size is 500 and it holds 1,200. Fund 6,000
        // is above target, so 20% of the fee, 20, goes to the fund; the Treasury takes the
        // protocol's 80 and the 700 above the size.
        assert_eq!(
            split_fee(&params(20, 50, 10), 100, 6_000, 1_200, Some(5_000)),
            Ok(FeeSplit {
                fund_usd: 20,
                tranche_after_usd: 500,
                treasury_usd: 780,
            })
        );
    }

    #[test]
    fn a_target_with_no_answer_means_below_target_and_a_tranche_that_is_not_full() {
        assert_eq!(
            split_fee(&params(20, 50, 10), 1_001, 1_000_000, 5, None),
            Ok(FeeSplit {
                fund_usd: 500,
                tranche_after_usd: 506,
                treasury_usd: 0,
            })
        );
    }

    #[test]
    fn a_split_adds_up_and_rounds_the_fund_s_part_down() {
        for (fee, fund, tranche, target) in [
            (0, 0, 0, Some(0)),
            (1, 0, 0, Some(1_000)),
            (3, 5_000, 0, Some(1_000)),
            (999, 10, 99, Some(1_000)),
            (12_345, 0, 0, None),
        ] {
            let split = split_fee(&params(20, 50, 10), fee, fund, tranche, target).unwrap();
            assert_eq!(
                split.fund_usd + split.tranche_after_usd + split.treasury_usd,
                fee + tranche,
                "{fee} {fund} {tranche} {target:?}"
            );
        }
        // 20% of 3 is 0.6: the fund takes 0 and the protocol 3.
        let split = split_fee(&params(20, 50, 10), 3, 5_000, 0, Some(1_000)).unwrap();
        assert_eq!(split.fund_usd, 0);
        assert_eq!(
            split_fee(&params(20, 50, 10), 1, 0, u128::MAX, None),
            Err(AmountOverflow)
        );
    }

    #[test]
    fn the_tranche_pays_first_then_the_fund() {
        assert_eq!(
            cover_shortfall(300, 1_000, 1_000, &[(user(1), 500)]),
            Ok(Cover {
                tranche_usd: 300,
                fund_usd: 0,
                shared: vec![],
                deficit_usd: 0,
            })
        );
        assert_eq!(
            cover_shortfall(1_500, 1_000, 2_000, &[(user(1), 500)]),
            Ok(Cover {
                tranche_usd: 1_000,
                fund_usd: 500,
                shared: vec![],
                deficit_usd: 0,
            })
        );
        assert_eq!(
            cover_shortfall(0, 1_000, 2_000, &[]),
            Ok(Cover {
                tranche_usd: 0,
                fund_usd: 0,
                shared: vec![],
                deficit_usd: 0,
            })
        );
    }

    #[test]
    fn what_is_left_is_shared_in_proportion_to_the_profit_of_the_day() {
        // Shortfall 1,000: tranche 100, fund 300, 600 to share over profits of 900 and 300:
        // 600 x 900 / 1,200 = 450 and 600 x 300 / 1,200 = 150.
        assert_eq!(
            cover_shortfall(1_000, 100, 300, &[(user(1), 900), (user(2), 300)]),
            Ok(Cover {
                tranche_usd: 100,
                fund_usd: 300,
                shared: vec![
                    LossShare {
                        account: user(1),
                        usd: 450,
                    },
                    LossShare {
                        account: user(2),
                        usd: 150,
                    },
                ],
                deficit_usd: 0,
            })
        );
    }

    #[test]
    fn a_share_never_exceeds_the_profit_and_the_rest_is_the_fund_s_deficit() {
        // 2,000 to share over profits of 900 and 300: each pays its whole profit, 800 is left.
        let cover = cover_shortfall(2_000, 0, 0, &[(user(1), 900), (user(2), 300)]).unwrap();
        assert_eq!(
            cover.shared.iter().map(|s| s.usd).collect::<Vec<_>>(),
            [900, 300]
        );
        assert_eq!(cover.deficit_usd, 800);
        // Nobody was profitable: the fund carries it all.
        assert_eq!(
            cover_shortfall(700, 100, 100, &[]),
            Ok(Cover {
                tranche_usd: 100,
                fund_usd: 100,
                shared: vec![],
                deficit_usd: 500,
            })
        );
    }

    #[test]
    fn rounding_falls_to_the_deficit_and_the_steps_add_up() {
        // 100 over three equal profits: 33 each, 1 left to the deficit. A profit of zero pays
        // nothing and is not listed.
        let profits = [(user(1), 7), (user(2), 7), (user(3), 7), (user(4), 0)];
        let cover = cover_shortfall(10, 0, 0, &profits).unwrap();
        assert_eq!(
            cover.shared.iter().map(|s| s.usd).collect::<Vec<_>>(),
            [3, 3, 3]
        );
        assert_eq!(cover.deficit_usd, 1);
        for shortfall in [0, 1, 20, 21, 22, 1_000] {
            let cover = cover_shortfall(shortfall, 4, 5, &profits).unwrap();
            let shared: u128 = cover.shared.iter().map(|s| s.usd).sum();
            assert_eq!(
                cover.tranche_usd + cover.fund_usd + shared + cover.deficit_usd,
                shortfall
            );
        }
        assert_eq!(
            cover_shortfall(1, 0, 0, &[(user(1), u128::MAX), (user(2), 1)]),
            Err(AmountOverflow)
        );
    }

    #[test]
    fn parameters_are_bounded() {
        for bad in [
            params(4, 50, 10),
            params(20, 101, 10),
            params(20, 50, 4),
            params(20, 50, 51),
        ] {
            assert!(
                matches!(bad.validate(), Err(RiskError::OutOfBounds { .. })),
                "{bad:?}"
            );
        }
        assert!(matches!(
            params(60, 50, 10).validate(),
            Err(RiskError::InvalidParameter { .. })
        ));
        params(5, 5, 5).validate().unwrap();
        params(100, 100, 50).validate().unwrap();
    }

    #[test]
    fn a_raise_applies_at_once_and_a_lowering_waits_for_the_timelock() {
        let mut state = RiskState::default();
        assert_eq!(state.default_fund_params(), params(20, 50, 10));

        assert_eq!(
            state.set_default_fund_params(params(30, 50, 20), admin(), 1),
            Ok(RiskChangeOutcome::Applied)
        );
        assert_eq!(state.default_fund_params(), params(30, 50, 20));

        // One parameter goes up and one down: the whole change waits.
        let outcome = state
            .set_default_fund_params(params(40, 60, 10), admin(), 2)
            .unwrap();
        let RiskChangeOutcome::Pending {
            action_id,
            executable_at_ns,
        } = outcome
        else {
            panic!("expected a pending action, got {outcome:?}");
        };
        assert_eq!(state.default_fund_params(), params(30, 50, 20));
        assert!(matches!(
            state.execute_action(action_id, &not_controller, admin(), executable_at_ns - 1),
            Err(RiskError::TimelockNotExpired { .. })
        ));
        state
            .execute_action(action_id, &not_controller, admin(), executable_at_ns)
            .unwrap();
        assert_eq!(state.default_fund_params(), params(40, 60, 10));
    }

    #[test]
    fn a_raise_withdraws_a_pending_lowering_and_a_stale_one_is_rejected() {
        let mut state = RiskState::default();
        state
            .set_default_fund_params(params(10, 50, 10), admin(), 1)
            .unwrap();
        assert_eq!(state.pending.len(), 1);
        state
            .set_default_fund_params(params(25, 50, 10), admin(), 2)
            .unwrap();
        assert!(state.pending.is_empty());

        let RiskChangeOutcome::Pending {
            action_id,
            executable_at_ns,
        } = state
            .set_default_fund_params(params(10, 50, 10), admin(), 3)
            .unwrap()
        else {
            panic!("expected a pending action");
        };
        assert!(matches!(
            state.pending[&action_id].action,
            TimelockedAction::ChangeDefaultFundParams { .. }
        ));
        // The parameters move under the pending action: it no longer starts from them.
        state.default_fund_mut().params = Some(params(25, 60, 10));
        assert!(matches!(
            state.execute_action(action_id, &not_controller, admin(), executable_at_ns),
            Err(RiskError::ActionNoLongerValid(_))
        ));
    }

    #[test]
    fn the_tranche_the_target_and_the_records_are_kept_per_domain() {
        let mut state = RiskState::default();
        assert_eq!(state.protocol_tranche(BalanceDomain::Settlement), 0);
        assert_eq!(state.default_fund_target(BalanceDomain::Settlement), None);

        state.set_protocol_tranche(BalanceDomain::Settlement, 70);
        state.publish_default_fund_target(BalanceDomain::Settlement, Some(900));
        assert_eq!(state.protocol_tranche(BalanceDomain::Settlement), 70);
        assert_eq!(state.protocol_tranche(BalanceDomain::Playground), 0);
        assert_eq!(
            state.default_fund_target(BalanceDomain::Settlement),
            Some(900)
        );
        assert_eq!(state.default_fund_target(BalanceDomain::Playground), None);

        state.set_protocol_tranche(BalanceDomain::Settlement, 0);
        state.publish_default_fund_target(BalanceDomain::Settlement, None);
        assert!(state.default_fund().tranches.is_empty());
        assert!(state.default_fund().targets.is_empty());
    }

    #[test]
    fn a_phase_four_state_decodes_without_the_default_fund() {
        /// `RiskState` as phase 4 persisted it, before `default_fund`.
        #[derive(CandidType)]
        struct PhaseFourRiskState {
            risk_admins: BTreeSet<Principal>,
            global: GlobalRiskParams,
            underlyings: BTreeMap<String, UnderlyingRiskParams>,
            calendars: BTreeMap<String, Vec<CalendarEvent>>,
            histories: BTreeMap<String, PriceHistory>,
            uploads: BTreeMap<u64, HistoryUpload>,
            pending: BTreeMap<u64, PendingAction>,
            audit: Vec<RiskAuditEntry>,
            next_event_id: u64,
            next_upload_id: u64,
            next_action_id: u64,
            prices: Option<PriceState>,
            marks: Option<MarkState>,
            stress: Option<StressState>,
        }
        let current = state();
        assert_eq!(current.default_fund, None);
        let blob = encode_one(PhaseFourRiskState {
            risk_admins: current.risk_admins.clone(),
            global: current.global.clone(),
            underlyings: current.underlyings.clone(),
            calendars: current.calendars.clone(),
            histories: current.histories.clone(),
            uploads: current.uploads.clone(),
            pending: current.pending.clone(),
            audit: current.audit.clone(),
            next_event_id: current.next_event_id,
            next_upload_id: current.next_upload_id,
            next_action_id: current.next_action_id,
            prices: current.prices.clone(),
            marks: current.marks.clone(),
            stress: current.stress.clone(),
        })
        .unwrap();
        let decoded: RiskState = decode_one(&blob).unwrap();
        assert_eq!(decoded, current);
        assert_eq!(decoded.default_fund_params(), DefaultFundParams::default());

        // And with a tranche, a target and a pending change, the state survives its own
        // encoding.
        let mut with_fund = current;
        with_fund.set_protocol_tranche(BalanceDomain::Settlement, 70);
        with_fund.publish_default_fund_target(BalanceDomain::Settlement, Some(900));
        with_fund
            .set_default_fund_params(params(10, 50, 10), admin(), 1)
            .unwrap();
        let round_trip: RiskState = decode_one(&encode_one(&with_fund).unwrap()).unwrap();
        assert_eq!(round_trip, with_fund);
    }
}
