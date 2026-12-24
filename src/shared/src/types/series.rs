mod listing;
mod requests;

use candid::{CandidType, Principal};
use hex::encode;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub use self::{
    listing::{ListSeriesParams, PaginationParams, SeriesPage},
    requests::{
        AddSeriesParams, AddSeriesResult, ForkSeriesParams, SeriesError, SocialLimits,
        UpdateSeriesMetadataParams, UpdateSeriesResult,
    },
};
use crate::{
    constants::MAX_LOCALE_LEN,
    types::{
        description::Description, domain::BalanceDomain, engine::EngineId, groups::TradingAccess,
        payout::PayoutUnit, price::Price, resolution::Resolution, trading_rules::TradingRules,
    },
};

/// A unique identifier for a derivative series.
/// Encapsulates a hex-encoded string derived from series parameters.
#[derive(
    CandidType, Serialize, Deserialize, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash,
)]
pub struct SeriesId(String);
impl From<String> for SeriesId {
    fn from(value: String) -> Self {
        Self(value)
    }
}
impl SeriesId {
    /// Returns the inner string representation of the series ID.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A unique identifier for an outcome in a categorical market.
#[derive(
    CandidType, Serialize, Deserialize, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash,
)]
pub struct OutcomeId(String);
impl From<String> for OutcomeId {
    fn from(value: String) -> Self {
        Self(value)
    }
}
impl OutcomeId {
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Metadata for a specific outcome in a categorical market.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Outcome {
    /// The unique identifier of the outcome.
    pub id: OutcomeId,
    /// A short title for the outcome (e.g., "Yes", "No", "Team A").
    pub title: String,
    /// An optional detailed description of the outcome.
    pub description: Option<Description>,
    /// An optional icon URL for the outcome.
    pub icon_url: Option<String>,
}

/// Defines the payoff structure for a derivative contract.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub enum PayoffType {
    /// A fixed payoff if the condition is met (all-or-nothing).
    Binary,
    /// Payoff based on the positive difference between underlying price and strike.
    Call,
    /// Payoff based on the positive difference between strike and underlying price.
    Put,
    /// A categorical market with multiple mutually exclusive outcomes.
    Categorical,
    /// A linear (delta-one) payoff `net_qty · (S_T − F)`: outright forwards,
    /// non-deliverable forwards (NDFs), and dated futures. The agreed forward
    /// rate `F` is the trade price (captured in reserved margin, like an option
    /// premium); settlement is bounded to `[0, settlement_cap]` to keep the
    /// system solvent without a running liquidation engine. See ADR 0001.
    Linear,
}
impl PayoffType {
    /// Returns the unique identifier bytes used for ID generation.
    #[must_use]
    pub fn as_id_bytes(&self) -> &'static [u8] {
        match self {
            PayoffType::Binary => b"BINARY",
            PayoffType::Call => b"CALL",
            PayoffType::Put => b"PUT",
            PayoffType::Categorical => b"CATEGORICAL",
            PayoffType::Linear => b"LINEAR",
        }
    }
}

/// Input data for settling a series.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub enum SettlementInput {
    /// Final price for scalar markets (Binary, Call, Put).
    Price(Price),
    /// Resolved winner for categorical markets.
    Outcome(OutcomeId),
}

/// Defines a specific derivative series (contract).
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct Series {
    /// Unique identifier computed from series parameters.
    pub series_id: SeriesId,
    /// The underlying asset ticker or identifier (e.g., "ICP/USD").
    pub underlying: String,
    /// Expiry timestamp in nanoseconds since UNIX epoch.
    pub expiry_ns: u64,
    /// Optional timestamp in nanoseconds since UNIX epoch at which trading opens.
    ///
    /// `None` means the series is tradeable from the moment it is registered:
    /// the historical behavior, and the canonical way to express "live now".
    /// `Some(t)` schedules the series: it is listed and discoverable immediately
    /// but trading is rejected until `t`. The window is inclusive at the open
    /// (`now >= start_ns` is live) and exclusive at the close (`now < expiry_ns`
    /// is unexpired), so a series is tradeable over `[start_ns, expiry_ns)`.
    ///
    /// Participates in `series_id` hashing (see [`Series::generate_id`]): two
    /// series that differ only in their trading window are distinct contracts,
    /// so a scheduled series can never silently collide with an already-live one
    /// and inherit a start date its creator did not ask for. To keep that
    /// guarantee meaningful, `None` is the only encoding of "already live":
    /// `add_series` rejects a `start_ns` at or before the current time, so the
    /// same market cannot exist under two ids.
    pub start_ns: Option<u64>,
    /// The mathematical payoff model used for this series.
    pub payoff_type: PayoffType,
    /// Target price for options, if applicable.
    pub strike: Option<Price>,
    /// Upper settlement bound for `Linear` series (forwards/NDF/futures): the
    /// fixing is clamped to `[0, settlement_cap]` at settlement and short margin
    /// is reserved as `cap − entry`. Compulsory for `Linear`, `None` otherwise.
    /// Additive `opt` field, so no state migration is required (see ADR 0001).
    pub settlement_cap: Option<Price>,
    /// The canonical number of decimals used for prices and strikes in this series.
    pub price_precision: u8,
    /// The unit in which the contract payoff is expressed.
    pub payout_unit: PayoutUnit,
    /// The defined outcomes for categorical markets (ordered).
    pub outcomes: Option<Vec<Outcome>>,
    /// The identifier of the oracle providing the settlement data.
    pub oracle_source: String,
    /// The principal identifier of the series creator.
    pub creator: Principal,
    /// Timestamp of series creation in nanoseconds since UNIX epoch.
    pub created_at_ns: u64,
    /// A short, descriptive title for the series.
    pub title: String,
    /// A detailed description of the series.
    pub description: Description,
    /// The settlement terms describing how this market resolves.
    ///
    /// Compulsory metadata: every series carries resolution terms. Like
    /// `title`/`description`/`locale`, it does NOT participate in `series_id`
    /// hashing (see [`Series::generate_id`]), so the same economic contract
    /// keeps a single id regardless of its resolution wording.
    pub resolution: Resolution,
    /// An optional icon URL for the market.
    pub icon_url: Option<String>,
    /// An optional banner URL for the market.
    pub banner_url: Option<String>,
    /// The domain this market belongs to (e.g. Playground, Settlement).
    pub balance_domain: BalanceDomain,
    /// The set of trading access policies governing who may trade this series.
    /// **Must never be empty**: every series carries at least one policy.
    ///
    /// Evaluated as a logical OR: a caller is authorized if **any** policy
    /// in the list grants them access.
    ///
    /// - `[Open]` → explicitly unrestricted (default).
    /// - `[Restricted { groups }]` → only group members may trade.
    /// - Multiple policies can coexist (e.g. `[Open, Restricted { groups }]`).
    pub trading_access: Vec<TradingAccess>,
    /// The Engine that created this series, if any.
    /// `None` for series created directly by a canister controller.
    pub engine_id: Option<EngineId>,
    /// The engine's [`TradingRules`] when the series was created, applied by the
    /// clearing to every order that opens exposure on it. `None` for a series
    /// whose engine set none, or with no engine. Metadata for the id: it does
    /// NOT participate in `series_id` hashing.
    pub trading_rules: Option<TradingRules>,
    /// If this series was forked from another, the source series ID.
    pub forked_from: Option<SeriesId>,
    /// Optional [BCP 47](https://www.rfc-editor.org/info/bcp47) language tag
    /// describing the language of `title`, `description`, and any
    /// `outcomes[].title` / `outcomes[].description`.
    ///
    /// Examples: `"en"`, `"en-US"`, `"es"`, `"zh-Hant-HK"`.
    ///
    /// `locale` is metadata: it does NOT participate in `series_id` hashing,
    /// so the same economic contract written in different languages must
    /// collide on the same id (otherwise liquidity would fragment across
    /// localized clones of the same market).
    ///
    /// When `None`, consumers should assume the default locale `"en"` and are
    /// responsible for translating into the user's preferred locale; the
    /// canister never stores translations on-chain.
    pub locale: Option<String>,
}
impl Series {
    /// Generates a unique [`SeriesId`] based on the contract parameters.
    ///
    /// The ID is computed using a SHA-256 hash of all defining parameters,
    /// ensuring that identical series have the same ID while preventing collisions.
    /// When `forked_from` is present, uses V4 domain separator and additionally
    /// hashes `fork_caller` and `fork_index` to guarantee distinct IDs across
    /// multiple forks of the same source by the same or different callers.
    #[must_use]
    pub fn generate_id(params: &SeriesIdParams<'_>) -> SeriesId {
        let mut hasher = Sha256::new();

        let version = if params.forked_from.is_some() {
            b"DERIV_SERIES_V4" as &[u8]
        } else {
            b"DERIV_SERIES_V3" as &[u8]
        };
        hasher.update(version);

        hasher.update(b"|DOMAIN|");
        match params.balance_domain {
            BalanceDomain::Playground => hasher.update(b"PLAYGROUND"),
            BalanceDomain::Settlement => hasher.update(b"SETTLEMENT"),
            BalanceDomain::ViciXp => hasher.update(b"VICI_XP"),
            BalanceDomain::Social => hasher.update(b"SOCIAL"),
        }

        // Explicit field separators to avoid ambiguity
        hasher.update(b"|UNDERLYING|");
        hasher.update(params.underlying.as_bytes());

        hasher.update(b"|EXPIRY|");
        hasher.update(params.expiry_ns.to_be_bytes());

        // Emitted only when a start is set, so unscheduled series (`None`) hash
        // byte-identically to how they did before `start_ns` existed. That keeps
        // every already-registered id stable without a domain-separator bump.
        if let Some(start_ns) = params.start_ns {
            hasher.update(b"|START|");
            hasher.update(start_ns.to_be_bytes());
        }

        hasher.update(b"|PAYOFF|");
        hasher.update(params.payoff_type.as_id_bytes());

        hasher.update(b"|STRIKE|");
        match params.strike {
            Some(p) => {
                hasher.update(p.value().to_be_bytes());
                hasher.update([p.decimals()]);
            }
            None => hasher.update(b"NONE"),
        }

        hasher.update(b"|PRECISION|");
        hasher.update([params.price_precision]);

        hasher.update(b"|PAYOUT_UNIT|");
        hasher.update(params.payout_unit.as_id_bytes());

        hasher.update(b"|OUTCOMES|");
        match params.outcomes {
            Some(list) => {
                for outcome in list {
                    hasher.update(outcome.id.as_str().as_bytes());
                    hasher.update(b",");
                }
            }
            None => hasher.update(b"NONE"),
        }

        hasher.update(b"|ORACLE|");
        hasher.update(params.oracle_source.as_bytes());

        // Appended only when present so existing (cap-less) series ids are
        // unchanged; distinguishes `Linear` series that differ only by their
        // settlement cap.
        if let Some(cap) = params.settlement_cap {
            hasher.update(b"|SETTLEMENT_CAP|");
            hasher.update(cap.value().to_be_bytes());
            hasher.update([cap.decimals()]);
        }

        if let Some(source) = params.forked_from {
            hasher.update(b"|FORKED_FROM|");
            hasher.update(source.as_str().as_bytes());

            if let Some(caller) = params.fork_caller {
                hasher.update(b"|FORK_CALLER|");
                hasher.update(caller.as_slice());
            }

            if let Some(index) = params.fork_index {
                hasher.update(b"|FORK_INDEX|");
                hasher.update(index.to_be_bytes());
            }
        }

        let series_id = encode(hasher.finalize());

        series_id.into()
    }

    /// Returns where `now` falls in this series' trading window.
    ///
    /// The window is `[start_ns, expiry_ns)`: inclusive at the open so the
    /// series is live at exactly the announced instant, exclusive at the close
    /// to match the pre-existing expiry semantics (a series expires *at*
    /// `expiry_ns`, see [`ListSeriesParams::matches_expiry`]).
    ///
    /// Expiry takes precedence over the start: because `start_ns < expiry_ns` is
    /// enforced at registration, any `now` at or past expiry is also past the
    /// start, so [`SeriesStatus::Expired`] is never ambiguous.
    #[must_use]
    pub fn status(&self, now: u64) -> SeriesStatus {
        if now >= self.expiry_ns {
            SeriesStatus::Expired
        } else if self.start_ns.is_some_and(|start| now < start) {
            SeriesStatus::Upcoming
        } else {
            SeriesStatus::Live
        }
    }

    /// Returns true when `now` falls inside this series' trading window.
    ///
    /// This is the registry's half of the "currently tradeable" predicate. It is
    /// purely a function of the clock and the series' own window. Settlement
    /// state and trading access are owned elsewhere and checked separately.
    #[must_use]
    pub fn is_tradeable_at(&self, now: u64) -> bool {
        matches!(self.status(now), SeriesStatus::Live)
    }

    /// Returns true when this series carries the minimal structural data its
    /// payoff model needs to be resolved.
    ///
    /// A market can be past expiry yet not meaningfully resolvable: a `Call`/`Put`
    /// with no `strike` has no reference to settle against (the clearing
    /// canister's `get_unit_payoff` returns `MissingStrike` for it), a
    /// `Categorical` with no declared `outcomes` has nothing to resolve to, and a
    /// `Linear` with no `settlement_cap` has no band to clamp the fixing into
    /// (`get_unit_payoff` returns `MissingSettlementCap`). A resolution solver
    /// should skip such a market rather than treat it as due work. `Binary` needs
    /// only the settlement price the oracle supplies at resolution, so it is
    /// always structurally resolvable.
    ///
    /// This is a pure function of the series (the settlement price itself is
    /// provided by the oracle at resolution time, not stored here), so it reports
    /// only whether the *contract* is resolvable, not whether an oracle value is
    /// available yet.
    #[must_use]
    pub fn has_resolvable_payoff(&self) -> bool {
        match self.payoff_type {
            PayoffType::Binary => true,
            PayoffType::Call | PayoffType::Put => self.strike.is_some(),
            PayoffType::Categorical => self.outcomes.as_ref().is_some_and(|o| !o.is_empty()),
            PayoffType::Linear => self.settlement_cap.is_some(),
        }
    }
}

/// Where a series sits in its trading window at a given instant.
///
/// Derived from `start_ns`/`expiry_ns` rather than stored, so it can never drift
/// out of sync with the timestamps it describes. Settlement state is deliberately
/// absent: it is owned by the clearing canister, and folding it in here would
/// make the registry's answer depend on state it does not hold.
#[derive(CandidType, Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum SeriesStatus {
    /// `start_ns` is set and still in the future: listed, but not yet tradeable.
    Upcoming,
    /// Inside the trading window: at or past `start_ns`, strictly before `expiry_ns`.
    Live,
    /// At or past `expiry_ns`.
    Expired,
}

/// Validates a [BCP 47](https://www.rfc-editor.org/info/bcp47)-shaped locale tag.
///
/// This is intentionally a *shape* check, not a registry-backed lookup: the
/// canister has no business validating against the IANA language subtag
/// registry. The check ensures:
///
/// - non-empty, ASCII-only,
/// - at most [`MAX_LOCALE_LEN`] characters,
/// - matches the regex `^[A-Za-z]{2,3}(-[A-Za-z0-9]{2,8})*$` (a primary language subtag of 2 or 3
///   ASCII letters, optionally followed by `-`- separated alphanumeric subtags of 2 to 8
///   characters).
///
/// Examples accepted: `"en"`, `"en-US"`, `"zh-Hant-HK"`, `"sr-Latn-RS"`.
/// Examples rejected: `""`, `"e"`, `"en_US"`, `"english"`, `"en-"`.
#[must_use]
pub fn is_valid_locale(locale: &str) -> bool {
    if locale.is_empty() || locale.chars().count() > MAX_LOCALE_LEN {
        return false;
    }
    if !locale.is_ascii() {
        return false;
    }

    let mut subtags = locale.split('-');

    let Some(primary) = subtags.next() else {
        return false;
    };
    let primary_len = primary.len();
    if !(2..=3).contains(&primary_len) || !primary.bytes().all(|b| b.is_ascii_alphabetic()) {
        return false;
    }

    for subtag in subtags {
        let len = subtag.len();
        if !(2..=8).contains(&len) || !subtag.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return false;
        }
    }

    true
}

/// Parameters used to generate a unique [`SeriesId`].
pub struct SeriesIdParams<'a> {
    pub underlying: &'a str,
    pub expiry_ns: u64,
    /// The trading-window open, if the series is scheduled. See [`Series::start_ns`].
    pub start_ns: Option<u64>,
    pub payoff_type: &'a PayoffType,
    pub strike: Option<&'a Price>,
    /// Upper settlement bound for `Linear` series; hashed only when present.
    pub settlement_cap: Option<&'a Price>,
    pub price_precision: u8,
    pub payout_unit: &'a PayoutUnit,
    pub outcomes: Option<&'a [Outcome]>,
    pub oracle_source: &'a str,
    pub balance_domain: BalanceDomain,
    pub forked_from: Option<&'a SeriesId>,
    /// The principal that created the fork. Required when `forked_from` is `Some`.
    pub fork_caller: Option<&'a Principal>,
    /// A per-caller monotonic index to distinguish multiple forks of the same source.
    /// Required when `forked_from` is `Some`.
    pub fork_index: Option<u64>,
}

#[cfg(test)]
mod tests;
