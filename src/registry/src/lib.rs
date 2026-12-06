pub mod api;
pub mod guards;
pub mod memory;
pub mod migrations;
pub mod utils;

use candid::Principal;
use ic_cdk::export_candid;
use ic_cdk_macros::{post_upgrade, pre_upgrade};
pub use shared::types::{
    engine::{
        Engine, EngineError, EngineId, EngineResult, EngineRole, GrantEngineRoleParams,
        RegisterEngineParams, RegisterEngineResult, RevokeEngineRoleParams, RoleGrant,
        SetEngineTradingRulesParams, UpdateEngineAdminsParams, UpdateEngineAllowedRolesParams,
        UpdateEngineParams,
    },
    groups::{
        CreateGroupParams, CreateGroupResult, Group, GroupError, GroupId, GroupResult,
        UpdateGroupAdminsParams, UpdateGroupMembersParams, UpdateGroupParams,
        UpdateTradingAccessParams,
    },
    oracle::{
        AddOracleParams, ManageOraclePrincipalsParams, Oracle, OracleError, OracleResult,
        UpdateOracleMetadataParams,
    },
    series::{
        AddSeriesParams, AddSeriesResult, ForkSeriesParams, ListSeriesParams, PaginationParams,
        Series, SeriesError, SeriesId, SeriesPage, SeriesStatus, SocialLimits,
        UpdateSeriesMetadataParams, UpdateSeriesResult,
    },
    TradingAccess,
};

#[pre_upgrade]
fn pre_upgrade() {
    memory::save_state();
}

#[post_upgrade]
fn post_upgrade() {
    memory::restore_state();
}

export_candid!();
