//! Types of a position transfer between two clearings (novation): the offer one clearing sends,
//! the answer the other gives, and what each keeps of it. The protocol is in
//! `docs/plans/position-novation-implementation.md`; the logic is in `crate::trade::novation`.

use core::time::Duration;

use candid::{CandidType, Principal};
use serde::{Deserialize, Serialize};
use shared::{
    constants::MINUTE_NS,
    types::{BalanceDomain, OutcomeId, Price, SeriesId},
};

use crate::types::{
    errors::{AmountOverflow, CommonError},
    trade::{PostTradeMarginError, TransferId},
    user::User,
};

/// The most legs one transfer carries, so an offer and the message that applies it stay bounded.
/// A larger book moves as several transfers, each netting to zero.
pub const MAX_TRANSFER_LEGS: usize = 100;

/// How long the destination may accept an offer, from the moment the source prepares it. Past
/// it the destination refuses the offer and the source asks for it to be cancelled.
pub const TRANSFER_ACCEPT_WINDOW_NS: u64 = 10 * MINUTE_NS;

/// How often the source asks again for the answer of a transfer it has not heard about.
pub const TRANSFER_RETRY_INTERVAL: Duration = Duration::from_mins(1);

/// One account's part of a transfer: the quantity that leaves its position on the source and
/// joins its position on the destination.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct TransferLeg {
    /// The account whose position moves.
    pub user: User,
    /// The quantity that moves, signed as the position it leaves (positive for a long, negative
    /// for a short) and no larger than it.
    pub qty: i128,
}

/// What the source clearing sends the destination: the legs of one series and outcome, which net
/// to zero, and the price both clearings value them at.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct PositionTransferOffer {
    /// The transfer, unique on the source clearing.
    pub transfer_id: TransferId,
    /// The series of every leg.
    pub series_id: SeriesId,
    /// The outcome of every leg, for a categorical series.
    pub outcome_id: Option<OutcomeId>,
    /// The price the legs leave the source and enter the destination at: each account's profit
    /// or loss up to it stays on the source, and its position on the destination starts from it.
    pub valuation_price: Price,
    /// The legs. Their quantities sum to zero.
    pub legs: Vec<TransferLeg>,
    /// When the offer stops being acceptable (nanoseconds since the UNIX epoch).
    pub expires_at_ns: u64,
}

/// A position that cannot change because a transfer that carries it is waiting for its answer.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct PositionInTransfer {
    /// The account holding the position.
    pub user: User,
    /// The transfer that holds it.
    pub transfer_id: TransferId,
}

/// Why a transfer is turned down. Either clearing gives these: the source before it prepares
/// anything, the destination as its answer.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub enum TransferRejection {
    /// The source withdrew the offer before the destination accepted it.
    Cancelled,
    /// The offer arrived at or after its deadline.
    Expired {
        /// The deadline of the offer.
        expires_at_ns: u64,
    },
    /// The transfer names no leg.
    NoLegs,
    /// The transfer names more legs than one transfer carries.
    TooManyLegs {
        /// The most legs allowed.
        max: u32,
    },
    /// A leg moves nothing.
    ZeroQuantity {
        /// The account of that leg.
        user: User,
    },
    /// A leg is larger than one request may carry (`MAX_ORDER_QTY` in
    /// `src/clearing/src/trade/rules.rs`). A larger position moves as several transfers.
    QuantityExceedsMaximum {
        /// The account of that leg.
        user: User,
        /// The largest quantity accepted, in contracts.
        max: i128,
    },
    /// A leg names the default fund's account, which only the clearing itself moves.
    DefaultFundAccount,
    /// Two legs name the same account.
    DuplicateAccount {
        /// The account named twice.
        user: User,
    },
    /// The legs do not net to zero, so the book they leave and the book they join would not
    /// balance.
    NotFlat {
        /// The sum of the legs' quantities.
        net_qty: i128,
    },
    /// The registry does not know the series.
    SeriesNotFound,
    /// The series is settled, or being settled, on this clearing.
    SeriesAlreadySettled,
    /// The trading window of the series has not opened.
    SeriesNotStarted {
        /// When it opens.
        start_ns: u64,
    },
    /// The trading window of the series has closed.
    SeriesExpired {
        /// When it closed.
        expiry_ns: u64,
    },
    /// The valuation price is above the most one contract of the series can pay.
    ValuationPriceOutOfBounds,
    /// A leg is not covered by the position it leaves: no position, one of the other sign, or a
    /// smaller one.
    LegExceedsPosition {
        /// The account of that leg.
        user: User,
        /// What the account holds.
        held: i128,
    },
    /// A position the transfer touches is held by another transfer.
    PositionInTransfer(PositionInTransfer),
    /// A leg's account has an order resting on the series and outcome of the transfer. The
    /// orders are cancelled first: one resting on a held position could not fill, and one placed
    /// to shrink the position would open a new one after the leg has left.
    RestingOrdersExist {
        /// The account.
        user: User,
    },
    /// A leg would open or grow a short `Call` or `Put` while the margin engine is not running
    /// (`docs/risk/margin-model.md`, phases 5 and 6).
    ShortOptionRequiresMarginEngine,
    /// The price index of the series' underlying is stale on the destination, where the legs
    /// would grow positions.
    DeleveragingOnly {
        /// The underlying whose index is stale.
        underlying: String,
    },
    /// An account's equity on the destination does not cover the margin it would hold there
    /// after the transfer.
    InsufficientMargin {
        /// The account.
        user: User,
        /// Its equity after the transfer.
        balance: u128,
        /// The margin it would have to hold.
        required: u128,
    },
    /// An account of the transfer is being moved to another principal.
    AccountUnderReassignment {
        /// The account.
        user: User,
    },
    /// A quantity, a margin or a balance of the transfer does not fit.
    MathOverflow,
    /// The series and the transfer do not go together: the margin of a leg has no figure.
    Calculation(String),
}

impl From<AmountOverflow> for TransferRejection {
    fn from(_: AmountOverflow) -> Self {
        Self::MathOverflow
    }
}

impl From<PostTradeMarginError> for TransferRejection {
    fn from(error: PostTradeMarginError) -> Self {
        match error {
            PostTradeMarginError::InsufficientMargin {
                user,
                balance,
                required,
            } => Self::InsufficientMargin {
                user,
                balance,
                required,
            },
            PostTradeMarginError::MathOverflow => Self::MathOverflow,
        }
    }
}

/// The destination's answer to an offer. It is given once and kept: asking again returns it.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub enum TransferAnswer {
    /// The legs are in the destination's book.
    Accepted,
    /// The destination holds nothing of the transfer and never will.
    Rejected(TransferRejection),
}

/// What one leg does to the account's position and balances on one clearing, computed before
/// anything is applied.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct LegChange {
    /// The account.
    pub user: User,
    /// The signed change the leg makes to the position.
    pub qty_delta: i128,
    /// The position's quantity once the leg is applied.
    pub qty_after: i128,
    /// The margin the position reserves before.
    pub margin_before: u128,
    /// The margin the position reserves after.
    pub margin_after: u128,
    /// What leaves the account's cash balance: the loss of the position held before, valued at
    /// the transfer's price (negative for a profit).
    pub cash_delta: i128,
}

/// Where a transfer stands on the clearing its legs leave.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub enum OutgoingTransferStatus {
    /// The legs are held in the book, unchanged, until the destination answers.
    Prepared,
    /// The destination accepted: the legs left the book and their margin is released.
    Committed,
    /// The destination turned the transfer down: the legs are free again, as they were.
    Aborted(TransferRejection),
}

/// A transfer, as the clearing its legs leave keeps it.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct OutgoingTransfer {
    /// The clearing the legs go to.
    pub destination: Principal,
    /// What was offered to it.
    pub offer: PositionTransferOffer,
    /// The balance domain of the series.
    pub balance_domain: BalanceDomain,
    /// What committing does to each leg's account, computed when the transfer was prepared.
    pub changes: Vec<LegChange>,
    /// Where the transfer stands.
    pub status: OutgoingTransferStatus,
    /// When it was prepared.
    pub prepared_at_ns: u64,
    /// When it was committed or aborted.
    pub resolved_at_ns: Option<u64>,
    /// Why the last call to the destination brought no answer, if it did not.
    pub last_error: Option<String>,
}

/// The key of a transfer on the clearing that answers it: transfer ids are unique per source.
pub type IncomingTransferKey = (Principal, TransferId);

/// An offer's answer, as the clearing that gave it keeps it.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct IncomingTransfer {
    /// The answer.
    pub answer: TransferAnswer,
    /// When it was given.
    pub answered_at_ns: u64,
}

/// Why a call of the transfer flow did nothing.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub enum PositionTransferError {
    /// A common error occurred.
    Common(CommonError),
    /// The transfer is not valid on this clearing; nothing was prepared.
    Refused(TransferRejection),
    /// The destination is this clearing.
    DestinationIsSelf,
    /// The registry does not list the destination as a clearing.
    DestinationNotAClearing {
        /// The destination asked for.
        destination: Principal,
    },
    /// The registry does not list the caller as a clearing, so its offer is not read.
    CallerNotAClearing {
        /// The caller.
        caller: Principal,
    },
    /// The transfer id was already used on this clearing for a different transfer.
    TransferIdReused(TransferId),
    /// This clearing holds no transfer with that id.
    TransferNotFound(TransferId),
    /// Another call is driving the same transfer.
    TransferInProgress(TransferId),
    /// The registry could not be asked; nothing was decided.
    Registry(String),
}
