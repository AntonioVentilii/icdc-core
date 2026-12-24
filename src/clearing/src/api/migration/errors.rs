use candid::CandidType;
use serde::{Deserialize, Serialize};

use crate::types::errors::{AmountOverflow, CommonError};

#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub enum MigrationError {
    /// A common error occurred.
    Common(CommonError),
    /// The two domains are the same.
    SameDomain,
    /// A deposit, a withdrawal, a settlement or a position transfer of the caller has not ended;
    /// retry once it has.
    InFlightPlansExist,
    /// The caller holds nothing in the source domain.
    NoStateTOMigrate,
    /// The source domain no longer holds what the plan recorded for the move (an asset balance
    /// or the reserved margin is below the planned amount). Nothing is moved.
    SourceStateChanged,
}

impl From<AmountOverflow> for MigrationError {
    fn from(overflow: AmountOverflow) -> Self {
        Self::Common(overflow.into())
    }
}
