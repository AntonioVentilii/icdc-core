//! Operations of the risk state on the price indices (phase 2 plan, sections 2.1, 2.2 and 2.4).
//!
//! Like the rest of `RiskState`, they take the caller and the time explicitly, so they are tested
//! without the Internet Computer.

use std::borrow::Cow;

use candid::Principal;
use shared::types::{AssetId, PayoffType, Series};

use crate::{
    api::risk::errors::RiskError,
    risk::{
        calendar::{day_of, NS_PER_DAY},
        fixed::Fixed,
        history::PricePoint,
        index::{
            index_underlying_of, IndexAttempt, IndexAttemptOutcome, IndexParams, IndexStatus,
            IndexValue, PriceState, UnderlyingIndex,
        },
        params::{
            DAILY_SAMPLE_WINDOW_NS, MULTIPLIER_BOUNDS, XRC_INDEX_INTERVAL_MAX_NS,
            XRC_INDEX_INTERVAL_MIN_NS,
        },
        state::{RiskChangeOutcome, RiskState},
        timelock::{ActionKey, TimelockedAction},
    },
};

fn no_longer_valid(reason: impl Into<String>) -> RiskError {
    RiskError::ActionNoLongerValid(reason.into())
}

fn check_xrc_index_interval(interval_ns: u64) -> Result<(), RiskError> {
    if !(XRC_INDEX_INTERVAL_MIN_NS..=XRC_INDEX_INTERVAL_MAX_NS).contains(&interval_ns) {
        return Err(RiskError::InvalidParameter {
            parameter: "interval_ns".to_owned(),
            reason: format!(
                "must be between {XRC_INDEX_INTERVAL_MIN_NS} and {XRC_INDEX_INTERVAL_MAX_NS} nanoseconds"
            ),
        });
    }
    Ok(())
}

impl RiskState {
    /// The price state, empty when none was ever stored.
    #[must_use]
    pub fn price_state(&self) -> Cow<'_, PriceState> {
        self.prices
            .as_ref()
            .map_or_else(|| Cow::Owned(PriceState::default()), Cow::Borrowed)
    }

    fn price_state_mut(&mut self) -> &mut PriceState {
        self.prices.get_or_insert_with(PriceState::default)
    }

    /// Configures the index of an underlying. The first configuration and any change that only
    /// tightens it apply at once; a loosening, or a change of source, waits behind the timelock.
    pub fn set_index_params(
        &mut self,
        raw_underlying: &str,
        params: IndexParams,
        caller: Principal,
        now_ns: u64,
    ) -> Result<RiskChangeOutcome, RiskError> {
        let underlying = self.known_underlying(raw_underlying)?;
        params.validate()?;
        let current = self
            .price_state()
            .indices
            .get(&underlying)
            .map(|i| i.params.clone());
        match current {
            None => {
                self.audit(
                    caller,
                    now_ns,
                    format!("configured {underlying} index: {params:?}"),
                );
                self.price_state_mut()
                    .indices
                    .insert(underlying, UnderlyingIndex::new(params));
                Ok(RiskChangeOutcome::Applied)
            }
            Some(current) if current == params => Ok(RiskChangeOutcome::Applied),
            Some(current) if params.tightens(&current) => {
                self.audit(
                    caller,
                    now_ns,
                    format!("tightened {underlying} index from {current:?} to {params:?}"),
                );
                self.withdraw_pending(
                    &ActionKey::IndexParams(underlying.clone()),
                    "superseded by a tightening",
                    caller,
                    now_ns,
                );
                if let Some(index) = self.price_state_mut().indices.get_mut(&underlying) {
                    index.params = params;
                }
                Ok(RiskChangeOutcome::Applied)
            }
            Some(current) => {
                let pending = self.propose(
                    TimelockedAction::ChangeIndexParams {
                        underlying,
                        from: current,
                        to: params,
                    },
                    caller,
                    now_ns,
                )?;
                Ok(Self::pending_outcome(&pending))
            }
        }
    }

    /// Executes a pending change of index parameters.
    pub(super) fn apply_index_params_change(
        &mut self,
        underlying: &str,
        from: &IndexParams,
        to: &IndexParams,
    ) -> Result<(), RiskError> {
        to.validate()?;
        let index = self
            .price_state_mut()
            .indices
            .get_mut(underlying)
            .ok_or_else(|| no_longer_valid(format!("{underlying} has no index")))?;
        if &index.params != from {
            return Err(no_longer_valid(format!(
                "the {underlying} index parameters changed after the proposal"
            )));
        }
        if to.xrc_symbol != from.xrc_symbol {
            index.change_source();
        }
        index.params = to.clone();
        Ok(())
    }

    /// Shortens the time between index rounds at once; lengthening it waits behind the timelock.
    pub fn set_xrc_index_interval(
        &mut self,
        interval_ns: u64,
        caller: Principal,
        now_ns: u64,
    ) -> Result<RiskChangeOutcome, RiskError> {
        check_xrc_index_interval(interval_ns)?;
        let current = self.price_state().xrc_index_interval_ns;
        if interval_ns == current {
            return Ok(RiskChangeOutcome::Applied);
        }
        if interval_ns < current {
            self.price_state_mut().xrc_index_interval_ns = interval_ns;
            self.audit(
                caller,
                now_ns,
                format!("shortened the index interval from {current} to {interval_ns} ns"),
            );
            self.withdraw_pending(
                &ActionKey::XrcIndexInterval,
                "superseded by a shortening",
                caller,
                now_ns,
            );
            return Ok(RiskChangeOutcome::Applied);
        }
        let pending = self.propose(
            TimelockedAction::ChangeXrcIndexInterval {
                from_ns: current,
                to_ns: interval_ns,
            },
            caller,
            now_ns,
        )?;
        Ok(Self::pending_outcome(&pending))
    }

    /// Executes a pending lengthening of the index interval.
    pub(super) fn apply_xrc_interval_change(
        &mut self,
        from_ns: u64,
        to_ns: u64,
    ) -> Result<(), RiskError> {
        check_xrc_index_interval(to_ns)?;
        let state = self.price_state_mut();
        if state.xrc_index_interval_ns != from_ns {
            return Err(no_longer_valid(format!(
                "the index interval is {} ns now, not {from_ns}",
                state.xrc_index_interval_ns
            )));
        }
        state.xrc_index_interval_ns = to_ns;
        Ok(())
    }

    /// Sets the IM multiplier applied while an index is stale. Nothing consumes it before phase 6.
    pub fn set_stale_multiplier(
        &mut self,
        multiplier: Fixed,
        caller: Principal,
        now_ns: u64,
    ) -> Result<(), RiskError> {
        MULTIPLIER_BOUNDS.check("stale_multiplier", multiplier)?;
        let current = self.price_state().stale_multiplier;
        if multiplier != current {
            self.price_state_mut().stale_multiplier = multiplier;
            self.audit(
                caller,
                now_ns,
                format!("set stale_multiplier from {current} to {multiplier}"),
            );
        }
        Ok(())
    }

    /// Points the indices at another Exchange Rate Canister (a test or local deployment).
    pub fn set_xrc_canister(
        &mut self,
        canister_id: Principal,
        caller: Principal,
        now_ns: u64,
    ) -> Result<(), RiskError> {
        if canister_id == Principal::anonymous() {
            return Err(RiskError::InvalidPrincipal("anonymous".to_owned()));
        }
        let current = self.price_state().xrc_canister;
        if canister_id != current {
            let state = self.price_state_mut();
            state.xrc_canister = canister_id;
            state
                .indices
                .values_mut()
                .for_each(UnderlyingIndex::change_source);
            self.audit(
                caller,
                now_ns,
                format!("set the exchange rate canister from {current} to {canister_id}"),
            );
        }
        Ok(())
    }

    /// The underlyings with an index, their symbol at the Exchange Rate Canister and the
    /// generation of that source, which a round hands back with the rate it fetched.
    #[must_use]
    pub fn index_sources(&self) -> Vec<(String, String, u64)> {
        self.price_state()
            .indices
            .iter()
            .map(|(u, i)| (u.clone(), i.params.xrc_symbol.clone(), i.source_generation))
            .collect()
    }

    /// Records one round's rate for an underlying: offers it to the index, keeps the outcome,
    /// audits transitions and appends the daily point. Returns the new value when the index
    /// moved. A rate fetched under another `source_generation` comes from a source that has
    /// since changed and is discarded without a trace.
    pub fn record_index_rate(
        &mut self,
        underlying: &str,
        source_generation: u64,
        rate: Result<IndexValue, IndexAttemptOutcome>,
        caller: Principal,
        now_ns: u64,
    ) -> Option<IndexValue> {
        let index = self
            .price_state_mut()
            .indices
            .get_mut(underlying)
            .filter(|i| i.source_generation == source_generation)?;
        let was_established = index.is_established();
        let was_pending = index.pending_jump.is_some();
        let outcome = match rate {
            Ok(value) => index
                .offer(value)
                .unwrap_or_else(|e| IndexAttemptOutcome::Rejected(e.to_string())),
            Err(outcome) => outcome,
        };
        index.last_attempt = Some(IndexAttempt {
            at_ns: now_ns,
            outcome: outcome.clone(),
        });
        let value = index.value;
        let pending = index.pending_jump;
        let transition = match (&outcome, value, pending) {
            (IndexAttemptOutcome::Accepted, Some(v), _) if !was_established => {
                Some(format!("first {underlying} index value {}", v.price))
            }
            (IndexAttemptOutcome::JumpConfirmed, Some(v), _) => {
                Some(format!("confirmed {underlying} index jump to {}", v.price))
            }
            (IndexAttemptOutcome::JumpPending, _, Some(p)) if !was_pending => Some(format!(
                "held {underlying} index jump to {} for confirmation",
                p.price
            )),
            _ => None,
        };
        if let Some(description) = transition {
            self.audit(caller, now_ns, description);
        }
        let accepted = value.filter(|_| outcome.is_accepted())?;
        self.sample_index(underlying, accepted, caller, now_ns);
        Some(accepted)
    }

    /// Appends the previous day's close when `value` was observed within the sampling window after
    /// 00:00 UTC, as the daily candles of the crypto backfill do.
    fn sample_index(
        &mut self,
        underlying: &str,
        value: IndexValue,
        caller: Principal,
        now_ns: u64,
    ) {
        if value.observed_at_ns % NS_PER_DAY > DAILY_SAMPLE_WINDOW_NS {
            return;
        }
        let Some(date) = day_of(value.observed_at_ns).checked_sub(1) else {
            return;
        };
        let point = PricePoint {
            date,
            price: value.price,
        };
        if self
            .histories
            .entry(underlying.to_owned())
            .or_default()
            .append_if_new(point)
        {
            self.audit(
                caller,
                now_ns,
                format!("sampled {underlying} on day {date} at {}", value.price),
            );
        }
    }

    /// The collateral asset an underlying's index prices, if any.
    #[must_use]
    pub fn collateral_priced_by(&self, underlying: &str) -> Option<AssetId> {
        self.underlyings
            .get(underlying)
            .and_then(|p| p.oracle_asset_id.clone())
    }

    /// Whether an established index prices `asset_id`, in which case no one else may.
    #[must_use]
    pub fn is_priced_by_index(&self, asset_id: &AssetId) -> bool {
        let prices = self.price_state();
        self.underlyings.iter().any(|(underlying, params)| {
            params.oracle_asset_id.as_ref() == Some(asset_id)
                && prices
                    .indices
                    .get(underlying)
                    .is_some_and(UnderlyingIndex::is_established)
        })
    }

    /// Whether an underlying is in deleveraging-only mode (section 5.4 of the design): its index
    /// has had a value and is stale now. An index that never had a value gates nothing, so
    /// configuring one cannot freeze its series before the first rate arrives.
    #[must_use]
    pub fn is_deleveraging_only(&self, underlying: &str, now_ns: u64) -> bool {
        self.price_state()
            .indices
            .get(underlying)
            .is_some_and(|i| i.is_established() && i.status(now_ns) == IndexStatus::Stale)
    }

    /// `stale_multiplier` while the underlying is in deleveraging-only mode, 1 otherwise. Part of
    /// `k_eff` (section 3 of the design); consumed from phase 6.
    #[must_use]
    pub fn stale_factor(&self, underlying: &str, now_ns: u64) -> Fixed {
        if self.is_deleveraging_only(underlying, now_ns) {
            self.price_state().stale_multiplier
        } else {
            Fixed::ONE
        }
    }

    /// The underlying in deleveraging-only mode that a series depends on, if any. Binary and
    /// Categorical series never depend on one: their loss is bounded by their collateral.
    #[must_use]
    pub fn deleveraging_only_series(&self, series: &Series, now_ns: u64) -> Option<String> {
        self.deleveraging_only_payoff(&series.payoff_type, &series.underlying, now_ns)
    }

    fn deleveraging_only_payoff(
        &self,
        payoff_type: &PayoffType,
        series_underlying: &str,
        now_ns: u64,
    ) -> Option<String> {
        if matches!(payoff_type, PayoffType::Binary | PayoffType::Categorical) {
            return None;
        }
        index_underlying_of(series_underlying)
            .filter(|underlying| self.is_deleveraging_only(underlying, now_ns))
    }

    /// The underlying in deleveraging-only mode whose index prices a collateral asset, if any.
    #[must_use]
    pub fn deleveraging_only_asset(&self, asset_id: &AssetId, now_ns: u64) -> Option<String> {
        self.underlyings
            .iter()
            .find(|(underlying, params)| {
                params.oracle_asset_id.as_ref() == Some(asset_id)
                    && self.is_deleveraging_only(underlying, now_ns)
            })
            .map(|(underlying, _)| underlying.clone())
    }

    /// The status of an underlying's index, or `None` when it has no index.
    #[must_use]
    pub fn index_status(&self, underlying: &str, now_ns: u64) -> Option<IndexStatus> {
        self.price_state()
            .indices
            .get(underlying)
            .map(|i| i.status(now_ns))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use candid::{decode_one, encode_one, CandidType, Principal};
    use shared::{
        constants::MINUTE_NS,
        types::{AssetId, PayoffType},
    };

    use crate::{
        api::risk::errors::RiskError,
        risk::{
            calendar::{CalendarEvent, NS_PER_DAY},
            fixed::Fixed,
            history::{HistoryUpload, PriceHistory},
            index::{IndexAttemptOutcome, IndexParams, IndexValue},
            params::{
                GlobalRiskParams, UnderlyingRiskParams, DEFAULT_TIMELOCK_DURATION_NS,
                DEFAULT_XRC_INDEX_INTERVAL_NS,
            },
            state::{RiskAuditEntry, RiskChangeOutcome, RiskState, UnderlyingParamsInput},
            timelock::PendingAction,
        },
    };

    const MIDNIGHT: u64 = 20_766 * NS_PER_DAY;
    const AFTER: u64 = MIDNIGHT + DEFAULT_TIMELOCK_DURATION_NS;

    fn admin() -> Principal {
        Principal::from_slice(&[1])
    }

    fn me() -> Principal {
        Principal::from_slice(&[7])
    }

    fn params() -> IndexParams {
        IndexParams {
            xrc_symbol: "BTC".to_owned(),
            min_sources: 3,
            jump_limit: Fixed::from_raw(100_000_000_000),
            stale_after_ns: 15 * MINUTE_NS,
        }
    }

    fn state() -> RiskState {
        let mut state = RiskState::default();
        state
            .set_underlying_params(
                "BTC",
                UnderlyingParamsInput {
                    lambda: Fixed::from_raw(940_000_000_000),
                    weekend_weight: Fixed::ONE,
                    floor_ratio: Fixed::from_raw(750_000_000_000),
                    mpor_days: 5,
                    oracle_asset_id: Some(AssetId::from("ckBTC".to_owned())),
                },
                admin(),
                MIDNIGHT,
            )
            .unwrap();
        state
    }

    fn rate(price: i64, at: u64) -> Result<IndexValue, IndexAttemptOutcome> {
        Ok(IndexValue {
            price: Fixed::from_int(price),
            observed_at_ns: at,
            sources: 5,
        })
    }

    #[test]
    fn an_index_needs_a_configured_underlying() {
        let mut state = RiskState::default();
        assert_eq!(
            state.set_index_params("BTC", params(), admin(), MIDNIGHT),
            Err(RiskError::UnknownUnderlying("BTC".to_owned()))
        );
    }

    #[test]
    fn first_configuration_and_tightening_apply_and_loosening_waits() {
        let mut state = state();
        assert_eq!(
            state.set_index_params("btc", params(), admin(), MIDNIGHT),
            Ok(RiskChangeOutcome::Applied)
        );
        let audited = state.audit.len();
        assert_eq!(
            state.set_index_params("BTC", params(), admin(), MIDNIGHT),
            Ok(RiskChangeOutcome::Applied)
        );
        assert_eq!(
            state.audit.len(),
            audited,
            "an unchanged value audits nothing"
        );

        let mut looser = params();
        looser.min_sources = 2;
        let Ok(RiskChangeOutcome::Pending { action_id, .. }) =
            state.set_index_params("BTC", looser.clone(), admin(), MIDNIGHT)
        else {
            panic!("a loosening must wait");
        };
        let mut other_source = params();
        other_source.xrc_symbol = "WBTC".to_owned();
        assert!(matches!(
            state.set_index_params("BTC", other_source, admin(), MIDNIGHT),
            Ok(RiskChangeOutcome::Pending { .. })
        ));
        assert!(
            !state.pending.contains_key(&action_id),
            "one pending change per underlying"
        );

        let mut tighter = params();
        tighter.min_sources = 4;
        assert_eq!(
            state.set_index_params("BTC", tighter.clone(), admin(), MIDNIGHT),
            Ok(RiskChangeOutcome::Applied)
        );
        assert!(
            state.pending.is_empty(),
            "a tightening withdraws the pending change"
        );

        let Ok(RiskChangeOutcome::Pending { action_id, .. }) =
            state.set_index_params("BTC", looser.clone(), admin(), MIDNIGHT)
        else {
            panic!("a loosening must wait");
        };
        state
            .execute_action(action_id, &|_| false, admin(), AFTER)
            .unwrap();
        assert_eq!(state.price_state().indices["BTC"].params, looser);
    }

    #[test]
    fn a_loosening_is_rejected_if_the_parameters_moved() {
        let mut state = state();
        state
            .set_index_params("BTC", params(), admin(), MIDNIGHT)
            .unwrap();
        let mut looser = params();
        looser.stale_after_ns = 30 * MINUTE_NS;
        let Ok(RiskChangeOutcome::Pending { action_id, .. }) =
            state.set_index_params("BTC", looser, admin(), MIDNIGHT)
        else {
            panic!("a loosening must wait");
        };
        // Another proposal on the same key replaces it, so move the value by hand.
        if let Some(index) = state.prices.as_mut().and_then(|p| p.indices.get_mut("BTC")) {
            index.params.min_sources = 5;
        }
        assert!(matches!(
            state.execute_action(action_id, &|_| false, admin(), AFTER),
            Err(RiskError::ActionNoLongerValid(_))
        ));
    }

    #[test]
    fn the_interval_shortens_at_once_and_lengthens_behind_the_timelock() {
        let mut state = state();
        assert_eq!(
            state.set_xrc_index_interval(2 * MINUTE_NS, admin(), MIDNIGHT),
            Ok(RiskChangeOutcome::Applied)
        );
        let Ok(RiskChangeOutcome::Pending { action_id, .. }) =
            state.set_xrc_index_interval(DEFAULT_XRC_INDEX_INTERVAL_NS, admin(), MIDNIGHT)
        else {
            panic!("a lengthening must wait");
        };
        assert_eq!(state.price_state().xrc_index_interval_ns, 2 * MINUTE_NS);
        state
            .execute_action(action_id, &|_| false, admin(), AFTER)
            .unwrap();
        assert_eq!(
            state.price_state().xrc_index_interval_ns,
            DEFAULT_XRC_INDEX_INTERVAL_NS
        );
        assert!(state
            .set_xrc_index_interval(10 * NS_PER_DAY, admin(), MIDNIGHT)
            .is_err());
    }

    #[test]
    fn rates_move_the_index_and_are_audited_on_transitions_only() {
        const NOON: u64 = NS_PER_DAY + 12 * 60 * MINUTE_NS;
        let mut state = state();
        state
            .set_index_params("BTC", params(), admin(), MIDNIGHT)
            .unwrap();
        let audited = state.audit.len();
        let first = state.record_index_rate("BTC", 0, rate(100, NOON), me(), MIDNIGHT);
        assert_eq!(first, state.price_state().indices["BTC"].value);
        assert_eq!(state.audit.len(), audited + 1, "the first value is audited");
        state.record_index_rate("BTC", 0, rate(101, NOON + MINUTE_NS), me(), MIDNIGHT);
        assert_eq!(state.audit.len(), audited + 1, "an ordinary update is not");
        assert!(state
            .record_index_rate("BTC", 0, rate(150, NOON + 2 * MINUTE_NS), me(), MIDNIGHT)
            .is_none());
        assert!(state
            .record_index_rate("BTC", 0, rate(151, NOON + 3 * MINUTE_NS), me(), MIDNIGHT)
            .is_some());
        assert_eq!(
            state.audit.len(),
            audited + 3,
            "the jump and its confirmation are"
        );

        let failure = Err(IndexAttemptOutcome::CallFailed("timeout".to_owned()));
        assert!(state
            .record_index_rate("BTC", 0, failure.clone(), me(), MIDNIGHT)
            .is_none());
        assert_eq!(
            state.price_state().indices["BTC"]
                .last_attempt
                .as_ref()
                .map(|a| a.outcome.clone()),
            failure.err()
        );
        assert!(state
            .record_index_rate("ETH", 0, rate(1, NOON), me(), MIDNIGHT)
            .is_none());
    }

    #[test]
    fn the_first_value_after_midnight_closes_the_previous_day_once() {
        let mut state = state();
        state
            .set_index_params("BTC", params(), admin(), MIDNIGHT)
            .unwrap();
        state.record_index_rate("BTC", 0, rate(100, MIDNIGHT - MINUTE_NS), me(), MIDNIGHT);
        assert!(!state.histories.contains_key("BTC"), "not in the window");
        state.record_index_rate(
            "BTC",
            0,
            rate(101, MIDNIGHT + 5 * MINUTE_NS),
            me(),
            MIDNIGHT,
        );
        state.record_index_rate(
            "BTC",
            0,
            rate(102, MIDNIGHT + 10 * MINUTE_NS),
            me(),
            MIDNIGHT,
        );
        let points = &state.histories["BTC"].points;
        assert_eq!(points.len(), 1);
        assert_eq!(points[0].date, 20_765);
        assert_eq!(points[0].price, Fixed::from_int(101));
        state.record_index_rate(
            "BTC",
            0,
            rate(103, MIDNIGHT + NS_PER_DAY + 2 * 60 * MINUTE_NS),
            me(),
            MIDNIGHT,
        );
        assert_eq!(
            state.histories["BTC"].points.len(),
            1,
            "a day without a value in the window is a gap"
        );
    }

    #[test]
    fn collateral_is_priced_by_an_established_index_only() {
        let mut state = state();
        let asset = AssetId::from("ckBTC".to_owned());
        assert!(!state.is_priced_by_index(&asset));
        state
            .set_index_params("BTC", params(), admin(), MIDNIGHT)
            .unwrap();
        assert!(
            !state.is_priced_by_index(&asset),
            "not before a first value"
        );
        state.record_index_rate("BTC", 0, rate(100, MINUTE_NS), me(), MIDNIGHT);
        assert!(state.is_priced_by_index(&asset));
        assert_eq!(state.collateral_priced_by("BTC"), Some(asset));
    }

    #[test]
    fn a_stale_established_index_puts_its_series_and_collateral_in_deleveraging_only() {
        const NOON: u64 = NS_PER_DAY + 12 * 60 * MINUTE_NS;
        let mut state = state();
        let asset = AssetId::from("ckBTC".to_owned());
        state
            .set_index_params("BTC", params(), admin(), MIDNIGHT)
            .unwrap();
        let late = NOON + 16 * MINUTE_NS + 1;
        assert!(
            !state.is_deleveraging_only("BTC", late),
            "an index that never had a value gates nothing"
        );

        state.record_index_rate("BTC", 0, rate(100, NOON), me(), NOON);
        assert!(!state.is_deleveraging_only("BTC", NOON + 15 * MINUTE_NS));
        assert_eq!(state.stale_factor("BTC", NOON), Fixed::ONE);
        assert!(state.is_deleveraging_only("BTC", late));
        assert_eq!(
            state.stale_factor("BTC", late),
            Fixed::from_raw(1_500_000_000_000)
        );

        for (payoff, underlying, gated) in [
            (PayoffType::Linear, "BTC", true),
            (PayoffType::Call, "btc/usd", true),
            (PayoffType::Put, "BTC/EUR", false),
            (PayoffType::Linear, "ETH", false),
            (PayoffType::Binary, "BTC", false),
            (PayoffType::Categorical, "BTC", false),
        ] {
            assert_eq!(
                state.deleveraging_only_payoff(&payoff, underlying, late),
                gated.then(|| "BTC".to_owned()),
                "{payoff:?} on {underlying}"
            );
        }
        assert_eq!(
            state.deleveraging_only_asset(&asset, late),
            Some("BTC".to_owned())
        );
        assert_eq!(
            state.deleveraging_only_asset(&AssetId::from("ckETH".to_owned()), late),
            None
        );

        state.record_index_rate("BTC", 0, rate(101, late), me(), late);
        assert!(
            !state.is_deleveraging_only("BTC", late),
            "a fresh value lifts it"
        );
    }

    #[test]
    fn a_source_change_starts_the_index_over_and_drops_rates_in_flight() {
        const NOON: u64 = NS_PER_DAY + 12 * 60 * MINUTE_NS;
        let mut state = state();
        state
            .set_index_params("BTC", params(), admin(), MIDNIGHT)
            .unwrap();
        state.record_index_rate("BTC", 0, rate(100, NOON), me(), NOON);
        assert!(state
            .record_index_rate("BTC", 0, rate(130, NOON + MINUTE_NS), me(), NOON)
            .is_none());
        assert!(state.price_state().indices["BTC"].pending_jump.is_some());

        // A new symbol, through the timelock, resets the value and the pending jump.
        let mut other_source = params();
        other_source.xrc_symbol = "WBTC".to_owned();
        let Ok(RiskChangeOutcome::Pending { action_id, .. }) =
            state.set_index_params("BTC", other_source, admin(), NOON)
        else {
            panic!("a change of source must wait");
        };
        state
            .execute_action(
                action_id,
                &|_| false,
                admin(),
                NOON + DEFAULT_TIMELOCK_DURATION_NS,
            )
            .unwrap();
        let index = &state.price_state().indices["BTC"];
        assert_eq!((index.value, index.pending_jump), (None, None));
        assert_eq!(index.source_generation, 1);
        assert_eq!(
            state.index_sources(),
            vec![("BTC".to_owned(), "WBTC".to_owned(), 1)]
        );

        // A rate fetched from the old source is dropped; one from the new source is a first value.
        assert!(state
            .record_index_rate("BTC", 0, rate(131, NOON + 2 * MINUTE_NS), me(), NOON)
            .is_none());
        assert_eq!(state.price_state().indices["BTC"].value, None);
        assert!(state
            .record_index_rate("BTC", 1, rate(131, NOON + 2 * MINUTE_NS), me(), NOON)
            .is_some());

        // So does a new Exchange Rate Canister, for every index.
        state
            .set_xrc_canister(Principal::from_slice(&[8]), admin(), NOON)
            .unwrap();
        let index = &state.price_state().indices["BTC"];
        assert_eq!((index.value, index.source_generation), (None, 2));
        let audited = state.audit.len();
        state
            .set_xrc_canister(Principal::from_slice(&[8]), admin(), NOON)
            .unwrap();
        assert_eq!(state.price_state().indices["BTC"].source_generation, 2);
        assert_eq!(
            state.audit.len(),
            audited,
            "setting the same canister changes nothing"
        );
    }

    #[test]
    fn a_collateral_asset_is_priced_by_one_underlying_only() {
        let mut state = state();
        let input = |asset: &str| UnderlyingParamsInput {
            lambda: Fixed::from_raw(940_000_000_000),
            weekend_weight: Fixed::ONE,
            floor_ratio: Fixed::from_raw(750_000_000_000),
            mpor_days: 5,
            oracle_asset_id: Some(AssetId::from(asset.to_owned())),
        };
        assert!(matches!(
            state.set_underlying_params("ETH", input("ckBTC"), admin(), MIDNIGHT),
            Err(RiskError::InvalidParameter { .. })
        ));
        state
            .set_underlying_params("ETH", input("ckETH"), admin(), MIDNIGHT)
            .unwrap();
        state
            .set_underlying_params("BTC", input("ckBTC"), admin(), MIDNIGHT)
            .unwrap();
    }

    #[test]
    fn a_phase_one_state_decodes_without_prices() {
        /// `RiskState` as phase 1 persisted it, before `prices`.
        #[derive(CandidType)]
        struct PhaseOneRiskState {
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
        }
        let phase_one = state();
        let blob = encode_one(PhaseOneRiskState {
            risk_admins: phase_one.risk_admins.clone(),
            global: phase_one.global.clone(),
            underlyings: phase_one.underlyings.clone(),
            calendars: phase_one.calendars.clone(),
            histories: phase_one.histories.clone(),
            uploads: phase_one.uploads.clone(),
            pending: phase_one.pending.clone(),
            audit: phase_one.audit.clone(),
            next_event_id: phase_one.next_event_id,
            next_upload_id: phase_one.next_upload_id,
            next_action_id: phase_one.next_action_id,
        })
        .unwrap();
        let decoded: RiskState = decode_one(&blob).unwrap();
        assert_eq!(decoded.prices, None);
        assert_eq!(decoded, phase_one);
    }
}
