use candid::CandidType;
use serde::{Deserialize, Serialize};
use shared::types::{DecimalValue, SeriesId};

/// Errors of the risk endpoints.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub enum RiskError {
    /// A value lies outside the hard bounds fixed in code.
    OutOfBounds {
        parameter: String,
        min: DecimalValue,
        max: DecimalValue,
    },
    /// A parameter is malformed or out of its allowed range.
    InvalidParameter { parameter: String, reason: String },
    /// The underlying identifier is malformed.
    InvalidUnderlying(String),
    /// No risk parameters exist for this underlying yet.
    UnknownUnderlying(String),
    /// A fixed-point computation failed (overflow, division by zero, logarithm of a non-positive
    /// value).
    ArithmeticError(String),
    /// No history upload with this id.
    UploadNotFound(u64),
    /// The upload no longer accepts chunks or sealing.
    UploadNotOpen(u64),
    /// A history chunk was rejected.
    InvalidHistoryChunk(String),
    /// The declared SHA-256 differs from the hash of the uploaded points. The computed hash is not
    /// returned: the declared hash must come from an independent off-chain computation on the
    /// public source, not be copied from the canister.
    HashMismatch,
    /// No pending action with this id.
    PendingActionNotFound(u64),
    /// The action cannot run before this time.
    TimelockNotExpired { executable_at_ns: u64 },
    /// The action no longer applies to the current state.
    ActionNoLongerValid(String),
    /// A storage limit was reached.
    LimitReached(String),
    /// Not enough history to estimate volatility.
    InsufficientHistory { returns: u32, required: u32 },
    /// The principal cannot take this role.
    InvalidPrincipal(String),
    /// No calendar event with this id for the underlying.
    CalendarEventNotFound(u64),
    /// The caller's role does not allow this change (for example, a controller may raise a
    /// multiplier but only a risk administrator may propose lowering it).
    Unauthorized(String),
    /// No stress scenario or stressed period with this id for the underlying.
    StressEntryNotFound(u64),
}

/// Why a portfolio, or its positions on one underlying, has no stressed loss
/// (`docs/risk/margin-model.md`, section 8.2). It answers with one of these, never with a figure.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub enum StressError {
    /// The clearing does not know the series of a position.
    UnknownSeries(SeriesId),
    /// The underlying has no stress scenario: its list has to be loaded first.
    NoScenarios(String),
    /// A series with an open position has no mark to revalue it from.
    NoMark {
        series_id: SeriesId,
        reason: MarkError,
    },
    /// A fixed-point computation failed.
    ArithmeticError(String),
}

/// Why a series has no mark (`docs/risk/margin-model.md`, section 5.2). A series without a mark
/// answers with one of these, never with a figure.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub enum MarkError {
    /// The clearing does not know this series.
    UnknownSeries,
    /// The payoff has no mark: `Binary` and `Categorical` series stay fully collateralized.
    NoMarkForPayoff,
    /// The series' underlying maps to no price index.
    NoIndex(String),
    /// The index of this underlying has never had a value.
    IndexNotEstablished(String),
    /// No money-market rate is set for this currency.
    RateNotSet(String),
    /// A `Call` or `Put` series without a strike.
    MissingStrike,
    /// No floored volatility for this underlying yet: too little history, or an estimate still
    /// provisional.
    VolatilityUnavailable(String),
    /// A fixed-point computation failed, or its result is not a price (a forward or a discount
    /// that is not positive).
    ArithmeticError(String),
}
