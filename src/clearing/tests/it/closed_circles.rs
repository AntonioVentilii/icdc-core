//! Restricted series: only the members of a group the series names may trade them
//! (`docs/architecture/closed-circles.md`).

use candid::{Nat, Principal};
use clearing::{
    api::trade::{errors::TradeError, results::SubmitMatchedTradeResult},
    types::trade::Side,
};
use shared::types::{
    engine::{EngineResult, EngineRole, UpdateEngineAllowedRolesParams},
    groups::{
        CreateGroupParams, CreateGroupResult, GroupError, GroupId, GroupResult,
        UpdateGroupAdminsParams, UpdateGroupMembersParams, UpdateTradingAccessParams,
    },
    series::{AddSeriesResult, PaginationParams, SeriesPage, SocialLimits},
    BalanceDomain, SeriesId, TradingAccess,
};

use crate::utils::{
    assertions::{assert_ok_value, assert_unauthorized},
    test_environment::{test_user, TestSetup},
    trade_helper::TradeHelperTrait as _,
    PicCanisterTrait as _,
};

/// A series restricted to a group `owner` created, traded by users who hold collateral, so that
/// only the group decides whether an order is taken.
struct Circle {
    env: TestSetup,
    owner: Principal,
    group_id: GroupId,
    series_id: SeriesId,
}

impl Circle {
    fn new() -> Self {
        let env = TestSetup::with_icp();
        env.setup_vusd();
        let owner = test_user(90);

        let created: CreateGroupResult = assert_ok_value(env.registry.update(
            owner,
            "create_group",
            (CreateGroupParams {
                name: "Circle".to_owned(),
                description: None,
                icon_url: None,
            },),
        ));
        let CreateGroupResult::Ok(group_id) = created else {
            panic!("the group was not created: {created:?}");
        };

        let source_id = env.add_binary_series("BTC", 1_000_000, BalanceDomain::Settlement);
        let forked = env.fork_binary_series(
            env.controller,
            &source_id,
            vec![TradingAccess::Restricted {
                groups: vec![group_id.clone()],
            }],
            None,
        );
        let AddSeriesResult::Ok(series_id) = forked else {
            panic!("the restricted series was not registered: {forked:?}");
        };

        Self {
            env,
            owner,
            group_id,
            series_id,
        }
    }

    /// `id` is one of the users the fixture funds on the ledger (54 to 58).
    fn funded_user(&self, id: u8) -> Principal {
        let user = test_user(id);
        self.env
            .deposit_collateral(user, "ICP", Nat::from(1_000_000_000_u128), None);
        user
    }

    fn change_members(&self, caller: Principal, method: &str, member: Principal) -> GroupResult {
        assert_ok_value(self.env.registry.update(
            caller,
            method,
            (UpdateGroupMembersParams {
                group_id: self.group_id.clone(),
                principals: vec![member],
            },),
        ))
    }

    fn order(&self, user: Principal, order_id: &str) -> SubmitMatchedTradeResult {
        self.env.submit_limit_order(
            user,
            order_id,
            self.series_id.clone(),
            Side::Buy,
            10,
            500_000,
        )
    }
}

fn assert_not_authorized(result: &SubmitMatchedTradeResult) {
    assert!(
        matches!(
            result,
            SubmitMatchedTradeResult::Err(TradeError::NotAuthorizedToTrade)
        ),
        "got {result:?}"
    );
}

#[test]
fn a_restricted_series_takes_orders_only_while_the_trader_is_a_member() {
    let circle = Circle::new();
    let member = circle.funded_user(54);
    let outsider = circle.funded_user(55);

    assert_not_authorized(&circle.order(member, "before_joining"));

    let added = circle.change_members(circle.owner, "add_group_members", member);
    assert!(matches!(added, GroupResult::Ok(true)), "got {added:?}");

    let accepted = circle.order(member, "as_a_member");
    assert!(
        matches!(accepted, SubmitMatchedTradeResult::Ok(_)),
        "got {accepted:?}"
    );
    assert_not_authorized(&circle.order(outsider, "as_an_outsider"));

    let removed = circle.change_members(circle.owner, "remove_group_members", member);
    assert!(matches!(removed, GroupResult::Ok(true)), "got {removed:?}");
    assert_not_authorized(&circle.order(member, "after_leaving"));
}

fn assert_group_unauthorized(result: &GroupResult) {
    assert!(
        matches!(result, GroupResult::Err(GroupError::Unauthorized)),
        "got {result:?}"
    );
}

/// An admin the owner names manages the members; one the owner removes, and anybody else, neither
/// names admins nor deletes the group.
#[test]
fn only_a_group_admin_names_admins_and_deletes_the_group() {
    let circle = Circle::new();
    let (admin, outsider) = (test_user(94), test_user(95));
    let change_admins = |caller: Principal, method: &str, principal: Principal| -> GroupResult {
        assert_ok_value(circle.env.registry.update(
            caller,
            method,
            (UpdateGroupAdminsParams {
                group_id: circle.group_id.clone(),
                principals: vec![principal],
            },),
        ))
    };
    let delete = |caller: Principal| -> GroupResult {
        assert_ok_value(circle.env.registry.update(
            caller,
            "delete_group",
            (circle.group_id.clone(),),
        ))
    };

    assert_group_unauthorized(&change_admins(outsider, "add_group_admins", outsider));
    assert_group_unauthorized(&delete(outsider));

    let named = change_admins(circle.owner, "add_group_admins", admin);
    assert!(matches!(named, GroupResult::Ok(true)), "got {named:?}");
    let added = circle.change_members(admin, "add_group_members", outsider);
    assert!(matches!(added, GroupResult::Ok(true)), "got {added:?}");

    let removed = change_admins(circle.owner, "remove_group_admins", admin);
    assert!(matches!(removed, GroupResult::Ok(true)), "got {removed:?}");
    assert_group_unauthorized(&delete(admin));

    let deleted = delete(circle.owner);
    assert!(matches!(deleted, GroupResult::Ok(true)), "got {deleted:?}");
}

/// The policies of a series, the roles an engine may grant and the limits on social markets belong
/// to the controllers, not to who created the group or the engine.
#[test]
fn only_a_controller_changes_who_may_trade_or_create() {
    let circle = Circle::new();
    let registry = &circle.env.registry;
    let owner = circle.owner;

    let opened: GroupResult = assert_ok_value(registry.update(
        owner,
        "update_trading_access",
        (UpdateTradingAccessParams {
            series_id: circle.series_id.clone(),
            trading_access: vec![TradingAccess::Open],
        },),
    ));
    assert_group_unauthorized(&opened);

    let engine_id = circle
        .env
        .register_engine("Circle engine", vec![EngineRole::Creator]);
    assert_unauthorized(&registry.update::<EngineResult, _>(
        owner,
        "update_engine_allowed_roles",
        (UpdateEngineAllowedRolesParams {
            engine_id,
            allowed_roles: vec![EngineRole::OracleAdmin],
        },),
    ));

    assert_unauthorized(&registry.update::<(), _>(
        owner,
        "set_social_limits",
        (SocialLimits {
            max_per_hour: u64::MAX,
            max_per_user: u64::MAX,
        },),
    ));
}

#[test]
fn only_a_group_admin_changes_its_members() {
    let circle = Circle::new();
    let outsider = circle.funded_user(54);

    let joined = circle.change_members(outsider, "add_group_members", outsider);

    assert_group_unauthorized(&joined);
    assert_not_authorized(&circle.order(outsider, "self_invited"));

    // A member trades, and invites nobody.
    let member = test_user(55);
    let added = circle.change_members(circle.owner, "add_group_members", member);
    assert!(matches!(added, GroupResult::Ok(true)), "got {added:?}");
    assert_group_unauthorized(&circle.change_members(member, "add_group_members", outsider));
    assert_not_authorized(&circle.order(outsider, "invited_by_a_member"));
}

/// The registry lists a restricted series to its creator, to the members of its groups and to a
/// controller. The creator here is not a controller, so each of them is seen on its own.
#[test]
fn a_restricted_series_is_listed_only_to_who_may_see_it() {
    let circle = Circle::new();
    let env = &circle.env;
    let (creator, member, outsider) = (test_user(91), test_user(92), test_user(93));
    let engine_id = env.register_engine("Listing engine", vec![EngineRole::Creator]);
    env.grant_engine_role(&engine_id, creator, EngineRole::Creator);
    let added = circle.change_members(circle.owner, "add_group_members", member);
    assert!(matches!(added, GroupResult::Ok(true)), "got {added:?}");
    let source_id = env.add_binary_series("ETH", 1_000_000, BalanceDomain::Settlement);
    let forked = env.fork_binary_series(
        creator,
        &source_id,
        vec![TradingAccess::Restricted {
            groups: vec![circle.group_id.clone()],
        }],
        Some(engine_id),
    );
    let AddSeriesResult::Ok(series_id) = forked else {
        panic!("the restricted series was not registered: {forked:?}");
    };

    let is_listed_to = |caller: Principal| {
        let page: SeriesPage = assert_ok_value(env.registry.query(
            caller,
            "list_series",
            (PaginationParams {
                limit: None,
                cursor: None,
            },),
        ));
        page.items
            .iter()
            .any(|series| series.series_id == series_id)
    };

    assert!(is_listed_to(creator));
    assert!(is_listed_to(member));
    assert!(is_listed_to(env.controller));
    assert!(!is_listed_to(outsider));
}
