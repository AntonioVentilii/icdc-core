use candid::CandidType;
use serde::{Deserialize, Serialize};

use crate::types::errors::{AmountOverflow, CommonError};

#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub enum MigrationError {
    Common(CommonError),
    SameDomain,
    InFlightPlansExist,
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
