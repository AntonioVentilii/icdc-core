use candid::CandidType;
use serde::{Deserialize, Serialize};

use crate::types::errors::{AmountOverflow, CommonError};

#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub enum MigrationError {
    Common(CommonError),
    SameDomain,
    InFlightPlansExist,
    NoStateTOMigrate,
}

impl From<AmountOverflow> for MigrationError {
    fn from(overflow: AmountOverflow) -> Self {
        Self::Common(overflow.into())
    }
}
