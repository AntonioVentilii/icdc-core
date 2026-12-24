//! The price index of each underlying (`docs/risk/margin-model.md`, sections 5.1 and 9.5; phase 2
//! plan, section 2.1).
//!
//! At launch every index is fed by the Exchange Rate Canister, which already takes a robust median
//! across exchanges. This module decides whether a rate it returns becomes the index: enough
//! sources, a timestamp later than the current one, and a move within the jump limit or confirmed
//! by a later rate. Everything here is pure; the call itself lives in `risk::xrc`.

use std::collections::BTreeMap;

use candid::{CandidType, Principal};
use serde::{Deserialize, Serialize};

use crate::{
    api::risk::errors::RiskError,
    risk::{
        fixed::{Fixed, FixedError},
        params::{
            canonical_underlying, DEFAULT_STALE_MULTIPLIER, DEFAULT_XRC_INDEX_INTERVAL_NS,
            JUMP_LIMIT_BOUNDS, MAX_XRC_SYMBOL_LEN, MIN_SOURCES_MAX, MIN_SOURCES_MIN,
            STALE_AFTER_MAX_NS, STALE_AFTER_MIN_NS, USD, XRC_CANISTER_ID,
        },
    },
};

/// How the index of an underlying is fed and when it is trusted.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct IndexParams {
    /// Symbol of the underlying at the Exchange Rate Canister, quoted against USD.
    pub xrc_symbol: String,
    /// Minimum number of exchanges that must have answered for a rate to be accepted.
    pub min_sources: u32,
    /// Largest move from the current index that is accepted without confirmation.
    pub jump_limit: Fixed,
    /// Age after which the index is stale.
    pub stale_after_ns: u64,
}

impl IndexParams {
    pub fn validate(&self) -> Result<(), RiskError> {
        let symbol_ok = !self.xrc_symbol.is_empty()
            && self.xrc_symbol.len() <= MAX_XRC_SYMBOL_LEN
            && self
                .xrc_symbol
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit());
        if !symbol_ok {
            return Err(RiskError::InvalidParameter {
                parameter: "xrc_symbol".to_owned(),
                reason: format!("must be 1 to {MAX_XRC_SYMBOL_LEN} characters of A-Z and 0-9"),
            });
        }
        if !(MIN_SOURCES_MIN..=MIN_SOURCES_MAX).contains(&self.min_sources) {
            return Err(RiskError::InvalidParameter {
                parameter: "min_sources".to_owned(),
                reason: format!("must be between {MIN_SOURCES_MIN} and {MIN_SOURCES_MAX}"),
            });
        }
        JUMP_LIMIT_BOUNDS.check("jump_limit", self.jump_limit)?;
        if !(STALE_AFTER_MIN_NS..=STALE_AFTER_MAX_NS).contains(&self.stale_after_ns) {
            return Err(RiskError::InvalidParameter {
                parameter: "stale_after_ns".to_owned(),
                reason: format!(
                    "must be between {STALE_AFTER_MIN_NS} and {STALE_AFTER_MAX_NS} nanoseconds"
                ),
            });
        }
        Ok(())
    }

    /// Whether `self` only tightens `current`: the same source, at least as many sources, a
    /// jump limit and a staleness bound no looser. Only such a change applies without the
    /// timelock.
    #[must_use]
    pub fn tightens(&self, current: &Self) -> bool {
        self.xrc_symbol == current.xrc_symbol
            && self.min_sources >= current.min_sources
            && self.jump_limit <= current.jump_limit
            && self.stale_after_ns <= current.stale_after_ns
    }
}

/// An accepted index value.
#[derive(CandidType, Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct IndexValue {
    /// USD per unit of the underlying.
    pub price: Fixed,
    /// When the source observed the price (the Exchange Rate Canister's timestamp).
    pub observed_at_ns: u64,
    /// Number of exchanges that answered.
    pub sources: u32,
}

/// What happened to the last rate offered to an index.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub enum IndexAttemptOutcome {
    /// The rate became the index.
    Accepted,
    /// The rate confirmed a pending jump and became the index.
    JumpConfirmed,
    /// The rate moved beyond the jump limit and waits for confirmation.
    JumpPending,
    /// Fewer exchanges answered than `min_sources`.
    TooFewSources { received: u32, required: u32 },
    /// The rate is not later than the current index, or than the jump that waits for confirmation.
    NotNewer,
    /// The answer could not be used (an error from the source, a malformed rate).
    Rejected(String),
    /// The call itself failed.
    CallFailed(String),
}

impl IndexAttemptOutcome {
    #[must_use]
    pub fn is_accepted(&self) -> bool {
        matches!(self, Self::Accepted | Self::JumpConfirmed)
    }
}

/// The last rate offered to an index, kept so a failing source is visible.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct IndexAttempt {
    pub at_ns: u64,
    pub outcome: IndexAttemptOutcome,
}

/// Whether an index can be relied on now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IndexStatus {
    Live,
    /// Live, with a move beyond the jump limit waiting for confirmation.
    JumpPending,
    /// Never accepted, or older than `stale_after`. A jump held unconfirmed does not refresh the
    /// value, so a disputed price goes stale like a missing one.
    Stale,
}

/// The index of one underlying.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct UnderlyingIndex {
    pub params: IndexParams,
    pub value: Option<IndexValue>,
    /// A move beyond the jump limit, waiting for a later rate near it to confirm it.
    pub pending_jump: Option<IndexValue>,
    pub last_attempt: Option<IndexAttempt>,
    /// Incremented whenever the source changes (the symbol, or the Exchange Rate Canister). A
    /// rate fetched under another generation comes from the old source and is discarded.
    pub source_generation: u64,
}

/// `|value / reference - 1| <= limit`, for a positive `reference`.
fn within(value: Fixed, reference: Fixed, limit: Fixed) -> Result<bool, FixedError> {
    let diff = value
        .raw()
        .checked_sub(reference.raw())
        .ok_or(FixedError::Overflow)?
        .checked_abs()
        .ok_or(FixedError::Overflow)?;
    Ok(Fixed::from_raw(diff) <= reference.checked_mul(limit)?)
}

impl UnderlyingIndex {
    #[must_use]
    pub fn new(params: IndexParams) -> Self {
        Self {
            params,
            value: None,
            pending_jump: None,
            last_attempt: None,
            source_generation: 0,
        }
    }

    /// Starts over on a new source: the value and any pending jump came from the old one, so
    /// neither may anchor or confirm a rate from the new one. The next rate is accepted as a
    /// first value, and rates still in flight from the old source are discarded.
    pub fn change_source(&mut self) {
        self.value = None;
        self.pending_jump = None;
        self.source_generation = self.source_generation.wrapping_add(1);
    }

    /// Offers a rate. Accepts it, holds it as a pending jump, or ignores it, and returns what
    /// happened. The caller records the outcome.
    pub fn offer(&mut self, offered: IndexValue) -> Result<IndexAttemptOutcome, FixedError> {
        if offered.sources < self.params.min_sources {
            return Ok(IndexAttemptOutcome::TooFewSources {
                received: offered.sources,
                required: self.params.min_sources,
            });
        }
        let Some(current) = self.value else {
            self.value = Some(offered);
            return Ok(IndexAttemptOutcome::Accepted);
        };
        let latest_seen = self.pending_jump.map_or(current.observed_at_ns, |p| {
            p.observed_at_ns.max(current.observed_at_ns)
        });
        if offered.observed_at_ns <= latest_seen {
            return Ok(IndexAttemptOutcome::NotNewer);
        }
        let limit = self.params.jump_limit;
        if within(offered.price, current.price, limit)? {
            self.value = Some(offered);
            self.pending_jump = None;
            return Ok(IndexAttemptOutcome::Accepted);
        }
        if let Some(pending) = self.pending_jump {
            if within(offered.price, pending.price, limit)? {
                self.value = Some(offered);
                self.pending_jump = None;
                return Ok(IndexAttemptOutcome::JumpConfirmed);
            }
        }
        self.pending_jump = Some(offered);
        Ok(IndexAttemptOutcome::JumpPending)
    }

    /// The status of the index at `now_ns`.
    #[must_use]
    pub fn status(&self, now_ns: u64) -> IndexStatus {
        match self.value {
            Some(value)
                if now_ns.saturating_sub(value.observed_at_ns) <= self.params.stale_after_ns =>
            {
                if self.pending_jump.is_some() {
                    IndexStatus::JumpPending
                } else {
                    IndexStatus::Live
                }
            }
            _ => IndexStatus::Stale,
        }
    }

    /// Whether the index has been accepted at least once. Until then nothing depends on it.
    #[must_use]
    pub fn is_established(&self) -> bool {
        self.value.is_some()
    }
}

/// The underlying whose index prices a series' underlying: `BASE` or `BASE/USD` maps to `BASE`.
/// Any other quote has no index in this phase, so the series is not tied to one.
#[must_use]
pub fn index_underlying_of(series_underlying: &str) -> Option<String> {
    let canonical = series_underlying.trim().to_ascii_uppercase();
    let base = match canonical.split_once('/') {
        None => canonical.as_str(),
        Some((base, quote)) if quote == USD => base,
        Some(_) => return None,
    };
    canonical_underlying(base).ok()
}

/// Everything the price index persists. Stored as the optional `prices` field of `RiskState`, so
/// a phase-1 blob decodes without it.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct PriceState {
    pub indices: BTreeMap<String, UnderlyingIndex>,
    /// The Exchange Rate Canister the indices are read from.
    pub xrc_canister: Principal,
    /// Time between two rounds of index updates.
    pub xrc_index_interval_ns: u64,
    /// IM multiplier while an underlying's index is stale (section 5.4). Published in `k_eff`;
    /// consumed from phase 6.
    pub stale_multiplier: Fixed,
}

impl Default for PriceState {
    fn default() -> Self {
        Self {
            indices: BTreeMap::new(),
            xrc_canister: XRC_CANISTER_ID,
            xrc_index_interval_ns: DEFAULT_XRC_INDEX_INTERVAL_NS,
            stale_multiplier: DEFAULT_STALE_MULTIPLIER,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        index_underlying_of, IndexAttemptOutcome, IndexParams, IndexStatus, IndexValue, PriceState,
        UnderlyingIndex,
    };
    use crate::risk::fixed::Fixed;

    const MINUTE: u64 = 60 * 1_000_000_000;

    fn params() -> IndexParams {
        IndexParams {
            xrc_symbol: "BTC".to_owned(),
            min_sources: 3,
            jump_limit: Fixed::from_raw(100_000_000_000),
            stale_after_ns: 15 * MINUTE,
        }
    }

    fn offer(price: i64, minute: u64, sources: u32) -> IndexValue {
        IndexValue {
            price: Fixed::from_int(price),
            observed_at_ns: minute * MINUTE,
            sources,
        }
    }

    fn index_at(price: i64, minute: u64) -> UnderlyingIndex {
        let mut index = UnderlyingIndex::new(params());
        assert_eq!(
            index.offer(offer(price, minute, 5)),
            Ok(IndexAttemptOutcome::Accepted)
        );
        index
    }

    #[test]
    fn the_first_rate_with_enough_sources_is_accepted() {
        let mut index = UnderlyingIndex::new(params());
        assert_eq!(index.status(0), IndexStatus::Stale);
        assert_eq!(
            index.offer(offer(100, 1, 2)),
            Ok(IndexAttemptOutcome::TooFewSources {
                received: 2,
                required: 3
            })
        );
        assert!(!index.is_established());
        assert_eq!(
            index.offer(offer(100, 1, 3)),
            Ok(IndexAttemptOutcome::Accepted)
        );
        assert!(index.is_established());
        assert_eq!(index.status(MINUTE), IndexStatus::Live);
    }

    #[test]
    fn moves_within_the_limit_are_accepted_and_old_rates_ignored() {
        let mut index = index_at(100, 1);
        assert_eq!(
            index.offer(offer(110, 2, 5)),
            Ok(IndexAttemptOutcome::Accepted)
        );
        assert_eq!(
            index.offer(offer(105, 2, 5)),
            Ok(IndexAttemptOutcome::NotNewer)
        );
        assert_eq!(
            index.offer(offer(105, 1, 5)),
            Ok(IndexAttemptOutcome::NotNewer)
        );
        assert_eq!(index.value.map(|v| v.price), Some(Fixed::from_int(110)));
    }

    #[test]
    fn a_jump_waits_for_a_later_rate_near_it() {
        let mut index = index_at(100, 1);
        assert_eq!(
            index.offer(offer(130, 2, 5)),
            Ok(IndexAttemptOutcome::JumpPending)
        );
        assert_eq!(index.value.map(|v| v.price), Some(Fixed::from_int(100)));
        assert_eq!(index.status(2 * MINUTE), IndexStatus::JumpPending);
        // The same observation cannot confirm itself.
        assert_eq!(
            index.offer(offer(130, 2, 5)),
            Ok(IndexAttemptOutcome::NotNewer)
        );
        assert_eq!(
            index.offer(offer(128, 3, 5)),
            Ok(IndexAttemptOutcome::JumpConfirmed)
        );
        assert_eq!(index.value.map(|v| v.price), Some(Fixed::from_int(128)));
        assert_eq!(index.pending_jump, None);
    }

    #[test]
    fn a_return_to_the_old_level_clears_the_jump() {
        let mut index = index_at(100, 1);
        index.offer(offer(130, 2, 5)).unwrap();
        assert_eq!(
            index.offer(offer(101, 3, 5)),
            Ok(IndexAttemptOutcome::Accepted)
        );
        assert_eq!(index.pending_jump, None);
    }

    #[test]
    fn an_unconfirmed_jump_leaves_the_value_to_go_stale() {
        let mut index = index_at(100, 1);
        index.offer(offer(130, 2, 5)).unwrap();
        // A different jump replaces it; neither refreshes the value.
        assert_eq!(
            index.offer(offer(170, 10, 5)),
            Ok(IndexAttemptOutcome::JumpPending)
        );
        assert_eq!(
            index.pending_jump.map(|p| p.price),
            Some(Fixed::from_int(170))
        );
        assert_eq!(index.status(16 * MINUTE), IndexStatus::JumpPending);
        assert_eq!(index.status(16 * MINUTE + 1), IndexStatus::Stale);
    }

    #[test]
    fn an_old_value_is_stale() {
        let index = index_at(100, 1);
        assert_eq!(index.status(16 * MINUTE), IndexStatus::Live);
        assert_eq!(index.status(16 * MINUTE + 1), IndexStatus::Stale);
    }

    #[test]
    fn tightening_keeps_the_source() {
        let current = params();
        let mut tighter = params();
        tighter.min_sources = 4;
        tighter.jump_limit = Fixed::from_raw(50_000_000_000);
        assert!(tighter.tightens(&current));
        let mut other_source = params();
        other_source.xrc_symbol = "WBTC".to_owned();
        assert!(!other_source.tightens(&current));
        let mut looser = params();
        looser.stale_after_ns += 1;
        assert!(!looser.tightens(&current));
    }

    #[test]
    fn parameters_are_bounded() {
        assert_eq!(params().validate(), Ok(()));
        let mut bad = params();
        bad.xrc_symbol = "btc".to_owned();
        assert!(bad.validate().is_err());
        let mut bad = params();
        bad.min_sources = 0;
        assert!(bad.validate().is_err());
        let mut bad = params();
        bad.jump_limit = Fixed::ONE;
        assert!(bad.validate().is_err());
        let mut bad = params();
        bad.stale_after_ns = MINUTE;
        assert!(bad.validate().is_err());
    }

    #[test]
    fn defaults_point_at_the_mainnet_exchange_rate_canister() {
        assert_eq!(
            PriceState::default().xrc_canister.to_text(),
            "uf6dk-hyaaa-aaaaq-qaaaq-cai"
        );
    }

    #[test]
    fn series_underlyings_map_to_usd_indices() {
        assert_eq!(index_underlying_of("BTC"), Some("BTC".to_owned()));
        assert_eq!(index_underlying_of(" btc/usd "), Some("BTC".to_owned()));
        assert_eq!(index_underlying_of("EUR/JPY"), None);
        assert_eq!(index_underlying_of("USD/JPY"), None);
        assert_eq!(index_underlying_of("RULES"), Some("RULES".to_owned()));
        assert_eq!(index_underlying_of("not an underlying"), None);
    }
}
