//! Liquidation on the current margin (`docs/risk/margin-model.md`, sections 3, 10.4 and 10.5;
//! `docs/plans/margin-liquidation-implementation.md`, decisions 12 to 17): the parameters, what
//! the engine keeps, and its rules as pure functions. `crate::risk::heartbeat` applies them to
//! the accounts.
//!
//! On the current margin the initial margin of an account in a balance domain is what its
//! positions and resting orders reserve, its maintenance margin is `mm_ratio` of that, and its
//! equity is cash plus collateral after haircut.

use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
};

use candid::{CandidType, Principal};
use serde::{Deserialize, Serialize};
use shared::types::{BalanceDomain, Price};

use crate::{
    api::risk::errors::RiskError,
    risk::{
        fixed::{Fixed, FixedError, SCALE},
        params::{
            ADL_PRICE_ADJUSTMENT_BOUNDS, HEARTBEAT_INTERVAL_MAX_NS, HEARTBEAT_INTERVAL_MIN_NS,
            LIQUIDATION_DISCOUNT_BOUNDS, LIQUIDATION_FEE_BOUNDS, LIQUIDATION_SLIPPAGE_BOUNDS,
            LIQUIDATION_STEP_BOUNDS, MM_RATIO_BOUNDS,
        },
        state::{RiskChangeOutcome, RiskState},
        timelock::{ActionKey, TimelockedAction},
    },
    types::{errors::AmountOverflow, user::User},
    utils::amounts::{fraction, mul, sum},
};

/// Accounts re-margined by one beat.
pub const REMARGIN_BATCH: usize = 200;
/// Liquidation steps one beat runs at most, one per account.
pub const LIQUIDATIONS_PER_BEAT: usize = 20;
/// A beat starts no new liquidation step once its message has used this many instructions.
pub const BEAT_INSTRUCTION_BUDGET: u64 = 2_000_000_000;
/// The largest uncovered losses kept per balance domain. The requirement is the sum of the two
/// largest; four are kept so that it can be recomputed when the two parties of a trade change.
pub const LARGEST_UNCOVERED_KEPT: usize = 4;
/// Decimals of the prices the engine trades at.
const ENGINE_PRICE_DECIMALS: u8 = 8;

/// The parameters of re-margining and liquidation.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct LiquidationParams {
    /// Maintenance margin as a fraction of initial margin.
    pub mm_ratio: Fixed,
    /// Time between two beats of re-margining and liquidation.
    pub heartbeat_interval_ns: u64,
    /// Fee on the notional a step closes, paid to the default fund.
    pub liquidation_fee: Fixed,
    /// How far from the mark a resting order may be priced and still take a step.
    pub liquidation_slippage: Fixed,
    /// The discount to the mark at which the default fund takes a step over.
    pub liquidation_discount: Fixed,
    /// The share of a position one step closes.
    pub liquidation_step: Fixed,
    /// How far the mark is moved in favour of the positions an auto-deleveraging reduces.
    pub adl_price_adjustment: Fixed,
}

impl Default for LiquidationParams {
    fn default() -> Self {
        Self {
            mm_ratio: Fixed::from_raw(800_000_000_000),
            heartbeat_interval_ns: 60_000_000_000,
            liquidation_fee: Fixed::from_raw(5_000_000_000),
            liquidation_slippage: Fixed::from_raw(10_000_000_000),
            liquidation_discount: Fixed::from_raw(20_000_000_000),
            liquidation_step: Fixed::from_raw(200_000_000_000),
            adl_price_adjustment: Fixed::from_raw(1_000_000_000),
        }
    }
}

impl LiquidationParams {
    /// Checks every parameter against its bounds.
    pub fn validate(&self) -> Result<(), RiskError> {
        MM_RATIO_BOUNDS.check("mm_ratio", self.mm_ratio)?;
        LIQUIDATION_FEE_BOUNDS.check("liquidation_fee", self.liquidation_fee)?;
        LIQUIDATION_SLIPPAGE_BOUNDS.check("liquidation_slippage", self.liquidation_slippage)?;
        LIQUIDATION_DISCOUNT_BOUNDS.check("liquidation_discount", self.liquidation_discount)?;
        LIQUIDATION_STEP_BOUNDS.check("liquidation_step", self.liquidation_step)?;
        ADL_PRICE_ADJUSTMENT_BOUNDS.check("adl_price_adjustment", self.adl_price_adjustment)?;
        if !(HEARTBEAT_INTERVAL_MIN_NS..=HEARTBEAT_INTERVAL_MAX_NS)
            .contains(&self.heartbeat_interval_ns)
        {
            return Err(RiskError::InvalidParameter {
                parameter: "heartbeat_interval_ns".to_owned(),
                reason: format!(
                    "must be between {HEARTBEAT_INTERVAL_MIN_NS} and {HEARTBEAT_INTERVAL_MAX_NS} nanoseconds"
                ),
            });
        }
        Ok(())
    }

    /// Whether these parameters only add protection to `current`: a higher maintenance margin
    /// or a shorter heartbeat, and nothing else changed. The fee, the slippage, the discount,
    /// the step and the adjustment have no direction that is safe for everyone, so a change of
    /// any of them waits.
    #[must_use]
    pub fn protects(&self, current: &Self) -> bool {
        self.mm_ratio >= current.mm_ratio
            && self.heartbeat_interval_ns <= current.heartbeat_interval_ns
            && Self {
                mm_ratio: current.mm_ratio,
                heartbeat_interval_ns: current.heartbeat_interval_ns,
                ..self.clone()
            } == *current
    }
}

/// What an account could lose under stress beyond its equity, in USD base units.
#[derive(CandidType, Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct Uncovered {
    pub account: User,
    pub usd: u128,
}

/// The pass over every account that re-margins them and sizes the default fund: where it
/// stands, and what it has found since it last started.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct Sweep {
    /// The last account re-margined; `None` when the next beat starts a new pass.
    pub cursor: Option<User>,
    /// The largest uncovered losses found so far, per balance domain, largest first.
    pub largest: BTreeMap<BalanceDomain, Vec<Uncovered>>,
    /// The balance domains where an account's stressed loss had no answer.
    pub no_answer: BTreeSet<BalanceDomain>,
}

/// What one beat did.
#[derive(CandidType, Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BeatReport {
    pub time_ns: u64,
    /// Accounts re-margined.
    pub remargined: u32,
    /// Liquidation steps run.
    pub steps: u32,
    /// Instructions the beat's two messages used, re-margining and liquidation.
    pub instructions: u64,
}

/// What the liquidation engine keeps.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct LiquidationState {
    /// The parameters in force; the defaults until a first change.
    pub params: Option<LiquidationParams>,
    /// The accounts in liquidation, with the balance domain.
    pub flagged: BTreeSet<(User, BalanceDomain)>,
    pub sweep: Sweep,
    /// The largest uncovered losses of the last complete pass, per balance domain: what the
    /// target was computed from.
    pub largest_uncovered: BTreeMap<BalanceDomain, Vec<Uncovered>>,
    pub last_beat: Option<BeatReport>,
    /// Beats that came due while the one before was still running, and were skipped.
    pub skipped_beats: u64,
}

/// `mm_ratio x initial margin`, rounded down.
///
/// # Errors
/// [`AmountOverflow`] when the ratio is negative.
pub fn maintenance_margin(initial_usd: u128, mm_ratio: Fixed) -> Result<u128, AmountOverflow> {
    share(initial_usd, mm_ratio)
}

fn share(amount: u128, ratio: Fixed) -> Result<u128, AmountOverflow> {
    let numerator = u128::try_from(ratio.raw()).map_err(|_| AmountOverflow)?;
    fraction(amount, numerator, SCALE.unsigned_abs())
}

/// The contracts one step closes of a position of `position` contracts: `step` of it, rounded
/// up, at least one and never more than the position.
///
/// # Errors
/// [`AmountOverflow`] when the figure does not fit.
pub fn step_quantity(position: u128, step: Fixed) -> Result<u128, AmountOverflow> {
    let numerator = u128::try_from(step.raw()).map_err(|_| AmountOverflow)?;
    let rounded_up = mul(position, numerator)?.div_ceil(SCALE.unsigned_abs());
    Ok(rounded_up.max(1).min(position))
}

/// The liquidation fee on `notional_usd`: `fee` of it, rounded down, and never more than the
/// equity the account is left with.
///
/// # Errors
/// [`AmountOverflow`] when the figure does not fit.
pub fn liquidation_fee(
    notional_usd: u128,
    fee: Fixed,
    equity_usd: i128,
) -> Result<u128, AmountOverflow> {
    Ok(share(notional_usd, fee)?.min(equity_usd.max(0).unsigned_abs()))
}

/// `mark x (1 + shift)` when `up`, `mark x (1 - shift)` otherwise.
pub fn shifted(mark: Fixed, shift: Fixed, up: bool) -> Result<Fixed, FixedError> {
    let factor = if up {
        Fixed::ONE.checked_add(shift)?
    } else {
        Fixed::ONE.checked_sub(shift)?
    };
    mark.checked_mul(factor)
}

/// A mark as the price of a trade, rounded down to eight decimals.
///
/// # Errors
/// [`FixedError::Negative`] for a negative mark.
pub fn engine_price(mark: Fixed) -> Result<Price, FixedError> {
    let unit = SCALE / 10_i128.pow(u32::from(ENGINE_PRICE_DECIMALS));
    u128::try_from(mark.raw() / unit)
        .map(|value| Price::new(value, ENGINE_PRICE_DECIMALS))
        .map_err(|_| FixedError::Negative)
}

/// The price of an order as a [`Fixed`], to compare with a mark.
pub fn order_price(price: &Price) -> Result<Fixed, FixedError> {
    let value = i128::try_from(price.value()).map_err(|_| FixedError::Overflow)?;
    Fixed::from_scaled(value, price.decimals())
}

/// Adds `uncovered` to `largest`, which stays sorted, largest first, and no longer than
/// [`LARGEST_UNCOVERED_KEPT`]. A loss of zero is not kept.
pub fn keep_largest(largest: &mut Vec<Uncovered>, uncovered: Uncovered) {
    if uncovered.usd == 0 {
        return;
    }
    let at = largest.partition_point(|kept| kept.usd >= uncovered.usd);
    largest.insert(at, uncovered);
    largest.truncate(LARGEST_UNCOVERED_KEPT);
}

/// The Cover 2 requirement: the sum of the two largest uncovered losses.
///
/// # Errors
/// [`AmountOverflow`] when the sum does not fit.
pub fn requirement(largest: &[Uncovered]) -> Result<u128, AmountOverflow> {
    sum(largest.iter().take(2).map(|kept| kept.usd))
}

/// The requirement once the accounts of `changed` have the uncovered losses given there, with
/// the others as `largest` holds them.
///
/// # Errors
/// [`AmountOverflow`] when the sum does not fit.
pub fn requirement_after(
    largest: &[Uncovered],
    changed: &[Uncovered],
) -> Result<u128, AmountOverflow> {
    let mut after: Vec<Uncovered> = largest
        .iter()
        .filter(|kept| changed.iter().all(|change| change.account != kept.account))
        .copied()
        .collect();
    for change in changed {
        keep_largest(&mut after, *change);
    }
    requirement(&after)
}

/// A position an auto-deleveraging may reduce: its account, its size in contracts and its
/// unrealised profit at the mark, in USD base units.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Opposite {
    pub account: User,
    pub size: u128,
    pub profit_usd: i128,
}

/// Shares `qty` contracts over `opposite` positions in proportion to their unrealised profit
/// (in proportion to their size when none is in profit), each share rounded down and never
/// above the position. What rounding leaves is given a contract at a time, in the order of the
/// list, to the positions that still have room. Returns the accounts with what each closes;
/// their sum is `qty`, or the whole of the positions when they are smaller than `qty`.
///
/// # Errors
/// [`AmountOverflow`] when a figure does not fit.
pub fn adl_allocation(
    qty: u128,
    opposite: &[Opposite],
) -> Result<Vec<(User, u128)>, AmountOverflow> {
    let in_profit = opposite.iter().any(|position| position.profit_usd > 0);
    let weight = |position: &Opposite| {
        if in_profit {
            position.profit_usd.max(0).unsigned_abs()
        } else {
            position.size
        }
    };
    let total = sum(opposite.iter().map(weight))?;
    let mut shares = Vec::with_capacity(opposite.len());
    for position in opposite {
        let pro_rata = if total == 0 {
            0
        } else {
            fraction(qty, weight(position), total)?
        };
        shares.push(pro_rata.min(position.size));
    }
    let mut left = qty.saturating_sub(sum(shares.iter().copied())?);
    // Each pass gives at most one contract to each position; it ends when nothing is left or
    // no position has room.
    while left > 0 {
        let mut given = false;
        for (taken, position) in shares.iter_mut().zip(opposite) {
            if left > 0 && *taken < position.size {
                *taken += 1;
                left -= 1;
                given = true;
            }
        }
        if !given {
            break;
        }
    }
    Ok(opposite
        .iter()
        .zip(shares)
        .filter(|(_, taken)| *taken > 0)
        .map(|(position, taken)| (position.account, taken))
        .collect())
}

fn no_longer_valid(reason: impl Into<String>) -> RiskError {
    RiskError::ActionNoLongerValid(reason.into())
}

impl RiskState {
    /// What the liquidation engine keeps; empty until something is written.
    #[must_use]
    pub fn liquidation(&self) -> Cow<'_, LiquidationState> {
        self.liquidation
            .as_ref()
            .map_or_else(|| Cow::Owned(LiquidationState::default()), Cow::Borrowed)
    }

    pub(super) fn liquidation_mut(&mut self) -> &mut LiquidationState {
        self.liquidation
            .get_or_insert_with(LiquidationState::default)
    }

    /// The parameters of re-margining and liquidation in force.
    #[must_use]
    pub fn liquidation_params(&self) -> LiquidationParams {
        self.liquidation().params.clone().unwrap_or_default()
    }

    /// Whether `user` is in liquidation in `domain`.
    #[must_use]
    pub fn in_liquidation(&self, user: User, domain: BalanceDomain) -> bool {
        self.liquidation
            .as_ref()
            .is_some_and(|state| state.flagged.contains(&(user, domain)))
    }

    /// Sets the parameters of re-margining and liquidation. A change that only adds protection
    /// ([`LiquidationParams::protects`]) applies at once; any other waits behind the timelock.
    pub fn set_liquidation_params(
        &mut self,
        params: LiquidationParams,
        caller: Principal,
        now_ns: u64,
    ) -> Result<RiskChangeOutcome, RiskError> {
        params.validate()?;
        let current = self.liquidation_params();
        if params == current {
            return Ok(RiskChangeOutcome::Applied);
        }
        if params.protects(&current) {
            self.audit(
                caller,
                now_ns,
                format!("tightened the liquidation parameters from {current:?} to {params:?}"),
            );
            self.withdraw_pending(
                &ActionKey::LiquidationParams,
                "superseded by a tightening",
                caller,
                now_ns,
            );
            self.liquidation_mut().params = Some(params);
            return Ok(RiskChangeOutcome::Applied);
        }
        let pending = self.propose(
            TimelockedAction::ChangeLiquidationParams {
                from: current,
                to: params,
            },
            caller,
            now_ns,
        )?;
        Ok(Self::pending_outcome(&pending))
    }

    /// Executes a pending change of the liquidation parameters.
    pub(super) fn apply_liquidation_params_change(
        &mut self,
        from: &LiquidationParams,
        to: &LiquidationParams,
    ) -> Result<(), RiskError> {
        to.validate()?;
        if &self.liquidation_params() != from {
            return Err(no_longer_valid(
                "the liquidation parameters changed after the proposal",
            ));
        }
        self.liquidation_mut().params = Some(to.clone());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use candid::{decode_one, encode_one, Principal};
    use shared::types::{BalanceDomain, Price};

    use super::{
        adl_allocation, engine_price, keep_largest, liquidation_fee, maintenance_margin,
        order_price, requirement, requirement_after, shifted, step_quantity, LiquidationParams,
        Opposite, Uncovered,
    };
    use crate::{
        api::risk::errors::RiskError,
        risk::{
            fixed::Fixed,
            marks::tests::{admin, not_controller},
            state::{RiskChangeOutcome, RiskState},
        },
        types::{errors::AmountOverflow, user::User},
    };

    fn percent(n: i128) -> Fixed {
        Fixed::from_raw(n * 10_000_000_000)
    }

    fn user(id: u8) -> User {
        User(Principal::from_slice(&[id]))
    }

    fn uncovered(id: u8, usd: u128) -> Uncovered {
        Uncovered {
            account: user(id),
            usd,
        }
    }

    #[test]
    fn the_defaults_are_the_design_s_and_within_bounds() {
        let defaults = LiquidationParams::default();
        defaults.validate().unwrap();
        assert_eq!(defaults.mm_ratio, percent(80));
        assert_eq!(defaults.heartbeat_interval_ns, 60_000_000_000);
        assert_eq!(defaults.liquidation_fee, Fixed::from_raw(5_000_000_000));
        assert_eq!(defaults.liquidation_slippage, percent(1));
        assert_eq!(defaults.liquidation_discount, percent(2));
        assert_eq!(defaults.liquidation_step, percent(20));
        assert_eq!(
            defaults.adl_price_adjustment,
            Fixed::from_raw(1_000_000_000)
        );
    }

    #[test]
    fn maintenance_is_a_share_of_initial_margin_rounded_down() {
        assert_eq!(maintenance_margin(10_000, percent(80)), Ok(8_000));
        assert_eq!(maintenance_margin(9, percent(80)), Ok(7));
        assert_eq!(maintenance_margin(0, percent(80)), Ok(0));
        assert_eq!(maintenance_margin(u128::MAX, percent(100)), Ok(u128::MAX));
        assert_eq!(maintenance_margin(1, percent(-1)), Err(AmountOverflow));
    }

    #[test]
    fn a_step_is_a_share_of_the_position_rounded_up_and_at_least_one_contract() {
        assert_eq!(step_quantity(10, percent(20)), Ok(2));
        assert_eq!(step_quantity(11, percent(20)), Ok(3));
        assert_eq!(step_quantity(1, percent(20)), Ok(1));
        assert_eq!(step_quantity(4, percent(20)), Ok(1));
        assert_eq!(step_quantity(7, percent(100)), Ok(7));
        assert_eq!(step_quantity(0, percent(20)), Ok(0));
        assert_eq!(step_quantity(u128::MAX, percent(20)), Err(AmountOverflow));
    }

    #[test]
    fn the_fee_is_a_share_of_the_notional_capped_at_the_equity_left() {
        let half_percent = Fixed::from_raw(5_000_000_000);
        // 0.5% of 200,000 USD is 1,000 USD.
        assert_eq!(
            liquidation_fee(2_000_000_000, half_percent, 9_000_000_000),
            Ok(10_000_000)
        );
        assert_eq!(
            liquidation_fee(2_000_000_000, half_percent, 7_500),
            Ok(7_500)
        );
        assert_eq!(liquidation_fee(2_000_000_000, half_percent, 0), Ok(0));
        assert_eq!(liquidation_fee(2_000_000_000, half_percent, -5), Ok(0));
        assert_eq!(liquidation_fee(199, half_percent, 1_000), Ok(0));
    }

    #[test]
    fn a_mark_moves_by_a_share_and_trades_at_eight_decimals() {
        let mark = Fixed::from_int(100_000);
        assert_eq!(
            shifted(mark, percent(2), false),
            Ok(Fixed::from_int(98_000))
        );
        assert_eq!(
            shifted(mark, percent(1), true),
            Ok(Fixed::from_int(101_000))
        );
        assert_eq!(
            engine_price(Fixed::from_int(98_000)),
            Ok(Price::new(9_800_000_000_000, 8))
        );
        // 0.123456789012 is cut to 0.12345678.
        assert_eq!(
            engine_price(Fixed::from_raw(123_456_789_012)),
            Ok(Price::new(12_345_678, 8))
        );
        assert!(engine_price(Fixed::from_int(-1)).is_err());
        assert_eq!(
            order_price(&Price::new(99_500_000_000, 6)),
            Ok(Fixed::from_int(99_500))
        );
    }

    #[test]
    fn the_requirement_is_the_sum_of_the_two_largest_uncovered_losses() {
        let mut largest = Vec::new();
        for (id, usd) in [
            (1, 50),
            (2, 0),
            (3, 400),
            (4, 70),
            (5, 300),
            (6, 10),
            (7, 60),
        ] {
            keep_largest(&mut largest, uncovered(id, usd));
        }
        assert_eq!(
            largest,
            [
                uncovered(3, 400),
                uncovered(5, 300),
                uncovered(4, 70),
                uncovered(7, 60)
            ]
        );
        assert_eq!(requirement(&largest), Ok(700));
        assert_eq!(requirement(&[]), Ok(0));
        assert_eq!(requirement(&[uncovered(1, 9)]), Ok(9));
        assert_eq!(
            requirement(&[uncovered(1, u128::MAX), uncovered(2, 1)]),
            Err(AmountOverflow)
        );
    }

    #[test]
    fn the_requirement_after_a_trade_replaces_the_figures_of_its_parties() {
        let largest = [
            uncovered(3, 400),
            uncovered(5, 300),
            uncovered(4, 70),
            uncovered(7, 60),
        ];
        // The largest falls to 100: 300 + 100.
        assert_eq!(requirement_after(&largest, &[uncovered(3, 100)]), Ok(400));
        // Both of the two largest fall to nothing: the next two stand, 70 + 60.
        assert_eq!(
            requirement_after(&largest, &[uncovered(3, 0), uncovered(5, 0)]),
            Ok(130)
        );
        // An account not among them rises above all: 900 + 400.
        assert_eq!(requirement_after(&largest, &[uncovered(9, 900)]), Ok(1_300));
        assert_eq!(requirement_after(&largest, &[]), Ok(700));
    }

    fn opposite(id: u8, size: u128, profit_usd: i128) -> Opposite {
        Opposite {
            account: user(id),
            size,
            profit_usd,
        }
    }

    #[test]
    fn deleveraging_is_shared_in_proportion_to_unrealised_profit() {
        // 10 contracts over profits of 300 and 100, a position at a loss taking none:
        // 10 x 300 / 400 = 7.5 and 10 x 100 / 400 = 2.5, rounded down to 7 and 2; the contract
        // left goes to the first position with room.
        assert_eq!(
            adl_allocation(
                10,
                &[
                    opposite(1, 50, 300),
                    opposite(2, 50, 100),
                    opposite(3, 50, -9)
                ]
            ),
            Ok(vec![(user(1), 8), (user(2), 2)])
        );
    }

    #[test]
    fn deleveraging_never_reduces_a_position_past_flat() {
        // The profitable position holds 3 contracts: it gives them all, and the rest goes to
        // the others a contract at a time.
        assert_eq!(
            adl_allocation(
                10,
                &[opposite(1, 3, 500), opposite(2, 50, 0), opposite(3, 50, -9)]
            ),
            Ok(vec![(user(1), 3), (user(2), 4), (user(3), 3)])
        );
        // The positions are smaller than the step: all of them close and the rest stays.
        assert_eq!(
            adl_allocation(10, &[opposite(1, 3, 5), opposite(2, 2, 5)]),
            Ok(vec![(user(1), 3), (user(2), 2)])
        );
        assert_eq!(adl_allocation(10, &[]), Ok(vec![]));
    }

    #[test]
    fn with_no_position_in_profit_deleveraging_is_shared_by_size() {
        assert_eq!(
            adl_allocation(
                6,
                &[opposite(1, 30, 0), opposite(2, 10, -4), opposite(3, 20, 0)]
            ),
            Ok(vec![(user(1), 3), (user(2), 1), (user(3), 2)])
        );
    }

    fn with(change: impl FnOnce(&mut LiquidationParams)) -> LiquidationParams {
        let mut params = LiquidationParams::default();
        change(&mut params);
        params
    }

    #[test]
    fn parameters_are_bounded() {
        for bad in [
            with(|p| p.mm_ratio = percent(49)),
            with(|p| p.mm_ratio = percent(101)),
            with(|p| p.liquidation_fee = percent(6)),
            with(|p| p.liquidation_slippage = percent(11)),
            with(|p| p.liquidation_discount = percent(11)),
            with(|p| p.liquidation_step = percent(4)),
            with(|p| p.adl_price_adjustment = percent(2)),
        ] {
            assert!(
                matches!(bad.validate(), Err(RiskError::OutOfBounds { .. })),
                "{bad:?}"
            );
        }
        for bad in [9_999_999_999, 600_000_000_001] {
            assert!(matches!(
                with(|p| p.heartbeat_interval_ns = bad).validate(),
                Err(RiskError::InvalidParameter { .. })
            ));
        }
        with(|p| p.heartbeat_interval_ns = 10_000_000_000)
            .validate()
            .unwrap();
    }

    #[test]
    fn more_protection_applies_at_once_and_anything_else_waits() {
        let mut state = RiskState::default();
        let tighter = with(|p| {
            p.mm_ratio = percent(90);
            p.heartbeat_interval_ns = 30_000_000_000;
        });
        assert_eq!(
            state.set_liquidation_params(tighter.clone(), admin(), 1),
            Ok(RiskChangeOutcome::Applied)
        );
        assert_eq!(state.liquidation_params(), tighter);

        // A lower maintenance margin, a longer heartbeat, and a parameter with no safe
        // direction each wait, even next to a tightening.
        for change in [
            with(|p| p.mm_ratio = percent(85)),
            with(|p| {
                p.mm_ratio = percent(90);
                p.heartbeat_interval_ns = 31_000_000_000;
            }),
            with(|p| {
                p.mm_ratio = percent(95);
                p.heartbeat_interval_ns = 30_000_000_000;
                p.liquidation_discount = percent(1);
            }),
        ] {
            assert!(matches!(
                state.set_liquidation_params(change, admin(), 2),
                Ok(RiskChangeOutcome::Pending { .. })
            ));
            assert_eq!(state.liquidation_params(), tighter);
        }
    }

    #[test]
    fn a_pending_change_executes_after_the_timelock_unless_the_parameters_moved() {
        let mut state = RiskState::default();
        let looser = with(|p| p.mm_ratio = percent(70));
        let RiskChangeOutcome::Pending {
            action_id,
            executable_at_ns,
        } = state
            .set_liquidation_params(looser.clone(), admin(), 1)
            .unwrap()
        else {
            panic!("a lowering waits");
        };
        assert!(matches!(
            state.execute_action(action_id, &not_controller, admin(), executable_at_ns - 1),
            Err(RiskError::TimelockNotExpired { .. })
        ));
        state
            .execute_action(action_id, &not_controller, admin(), executable_at_ns)
            .unwrap();
        assert_eq!(state.liquidation_params(), looser);

        let RiskChangeOutcome::Pending {
            action_id,
            executable_at_ns,
        } = state
            .set_liquidation_params(with(|p| p.mm_ratio = percent(60)), admin(), 2)
            .unwrap()
        else {
            panic!("a lowering waits");
        };
        // A tightening in between withdraws it.
        state
            .set_liquidation_params(with(|p| p.mm_ratio = percent(75)), admin(), 3)
            .unwrap();
        assert!(matches!(
            state.execute_action(action_id, &not_controller, admin(), executable_at_ns),
            Err(RiskError::PendingActionNotFound(_))
        ));
    }

    #[test]
    fn the_state_survives_its_own_encoding_with_and_without_the_engine_s_part() {
        let mut state = RiskState::default();
        let earlier: RiskState = decode_one(&encode_one(&state).unwrap()).unwrap();
        assert_eq!(earlier.liquidation, None);
        assert!(!earlier.in_liquidation(user(1), BalanceDomain::Settlement));

        state
            .set_liquidation_params(with(|p| p.mm_ratio = percent(90)), admin(), 1)
            .unwrap();
        state
            .liquidation_mut()
            .flagged
            .insert((user(1), BalanceDomain::Settlement));
        keep_largest(
            state
                .liquidation_mut()
                .sweep
                .largest
                .entry(BalanceDomain::Settlement)
                .or_default(),
            uncovered(1, 5),
        );
        let round_trip: RiskState = decode_one(&encode_one(&state).unwrap()).unwrap();
        assert_eq!(round_trip, state);
    }
}
