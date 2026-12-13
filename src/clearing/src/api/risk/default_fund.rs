//! Endpoints of the default fund (`docs/risk/margin-model.md`, section 10.5): its parameters, a
//! contribution, and the public reads of the fund and of the waterfall's records.

use ic_cdk::api::{is_controller, msg_caller};
use ic_cdk_macros::{query, update};

use super::{
    api::{change_view, decimal, fixed},
    errors::RiskError,
    params::{
        BalanceDomainParams, ContributeToDefaultFundParams, ListWaterfallRecordsParams,
        SetDefaultFundParamsParams,
    },
    results::{
        ContributeToDefaultFundResult, DefaultFundParamsView, DefaultFundResult, DefaultFundView,
        LossShareView, RiskChangeResult, WaterfallRecordView,
    },
};
use crate::{
    guards::{caller_is_not_anonymous, caller_is_risk_admin},
    memory::RISK_STATE,
    risk::{
        default_fund::{DefaultFundParams, WaterfallRecord},
        waterfall::{contribute, default_fund_account, fund_reading},
    },
    types::user::User,
    utils::system::now_ns,
};

const DEFAULT_RECORDS_LIMIT: u32 = 100;
const MAX_RECORDS_LIMIT: u32 = 1_000;

pub(super) fn default_fund_params_view(
    params: &DefaultFundParams,
) -> Result<DefaultFundParamsView, RiskError> {
    Ok(DefaultFundParamsView {
        fee_share: decimal(params.fee_share)?,
        fee_share_below_target: decimal(params.fee_share_below_target)?,
        protocol_tranche_ratio: decimal(params.protocol_tranche_ratio)?,
    })
}

/// Sets how fees are shared with the default fund and the size of the protocol tranche. A change
/// that lowers none of the three applies at once; any other waits behind the timelock.
#[update(guard = "caller_is_risk_admin")]
#[must_use]
pub fn set_default_fund_params(params: SetDefaultFundParamsParams) -> RiskChangeResult {
    let SetDefaultFundParamsParams {
        fee_share,
        fee_share_below_target,
        protocol_tranche_ratio,
    } = params;
    let parsed = || {
        Ok(DefaultFundParams {
            fee_share: fixed("fee_share", &fee_share)?,
            fee_share_below_target: fixed("fee_share_below_target", &fee_share_below_target)?,
            protocol_tranche_ratio: fixed("protocol_tranche_ratio", &protocol_tranche_ratio)?,
        })
    };
    parsed()
        .and_then(|params| {
            RISK_STATE.with(|s| {
                s.borrow_mut()
                    .set_default_fund_params(params, msg_caller(), now_ns())
            })
        })
        .map(change_view)
        .into()
}

/// The default fund of a balance domain: what it can pay, the deficit it carries, the protocol
/// tranche, the target and the parameters in force.
#[query]
#[must_use]
pub fn get_default_fund(params: BalanceDomainParams) -> DefaultFundResult {
    let BalanceDomainParams { domain } = params;
    fund_reading(domain)
        .map_err(|_| RiskError::ArithmeticError("the fund's equity does not fit".to_owned()))
        .and_then(|reading| {
            Ok(DefaultFundView {
                domain,
                account: default_fund_account().principal(),
                balance_usd: reading.balance_usd,
                deficit_usd: reading.deficit_usd,
                protocol_tranche_usd: reading.tranche_usd,
                target_usd: reading.target_usd,
                params: default_fund_params_view(
                    &RISK_STATE.with(|s| s.borrow().default_fund_params()),
                )?,
            })
        })
        .into()
}

/// A record as `reader` may see it: every figure, and an account only when it is the reader's
/// own or the reader is a controller.
fn record_view(record: &WaterfallRecord, reader: User, sees_accounts: bool) -> WaterfallRecordView {
    let named = |account: User| (sees_accounts || account == reader).then(|| account.principal());
    WaterfallRecordView {
        id: record.id,
        time_ns: record.time_ns,
        account: named(record.account),
        domain: record.domain,
        cause: record.cause.clone(),
        collateral_usd: record.collateral_usd,
        shortfall_usd: record.shortfall_usd,
        tranche_usd: record.tranche_usd,
        fund_usd: record.fund_usd,
        shared: record
            .shared
            .iter()
            .map(|share| LossShareView {
                account: named(share.account),
                usd: share.usd,
            })
            .collect(),
        deficit_usd: record.deficit_usd,
    }
}

/// A page of the passes of accounts through the default waterfall, oldest first. The figures
/// are public; an account is named only to itself and to a controller.
#[query]
#[must_use]
pub fn list_waterfall_records(params: ListWaterfallRecordsParams) -> Vec<WaterfallRecordView> {
    let ListWaterfallRecordsParams { from_id, limit } = params;
    let limit = limit
        .unwrap_or(DEFAULT_RECORDS_LIMIT)
        .min(MAX_RECORDS_LIMIT) as usize;
    let from = usize::try_from(from_id.unwrap_or(0)).unwrap_or(usize::MAX);
    let reader = msg_caller();
    let sees_accounts = is_controller(&reader);
    RISK_STATE.with(|s| {
        s.borrow()
            .default_fund()
            .records
            .iter()
            .skip(from)
            .take(limit)
            .map(|record| record_view(record, User(reader), sees_accounts))
            .collect()
    })
}

/// Moves cash of the caller's account to the default fund of a balance domain, one way. Checked
/// like a withdrawal: the equity left must cover the caller's reserved margin.
#[update(guard = "caller_is_not_anonymous")]
#[must_use]
pub fn contribute_to_default_fund(
    params: ContributeToDefaultFundParams,
) -> ContributeToDefaultFundResult {
    let ContributeToDefaultFundParams { domain, amount_usd } = params;
    contribute(User(msg_caller()), domain, amount_usd, now_ns()).into()
}

#[cfg(test)]
mod tests {
    use candid::Principal;
    use shared::types::BalanceDomain;

    use super::record_view;
    use crate::{
        risk::default_fund::{LossShare, WaterfallCause, WaterfallRecord},
        types::user::User,
    };

    #[test]
    fn a_record_names_an_account_only_to_itself_and_to_a_controller() {
        let user = |id: u8| User(Principal::from_slice(&[id]));
        let record = WaterfallRecord {
            id: 3,
            time_ns: 9,
            account: user(1),
            domain: BalanceDomain::Settlement,
            cause: WaterfallCause::Settlement("series".to_owned().into()),
            collateral_usd: 10,
            shortfall_usd: 100,
            tranche_usd: 20,
            fund_usd: 30,
            shared: vec![
                LossShare {
                    account: user(2),
                    usd: 40,
                },
                LossShare {
                    account: user(3),
                    usd: 5,
                },
            ],
            deficit_usd: 5,
        };

        let public = record_view(&record, user(9), false);
        assert_eq!(public.account, None);
        assert!(public.shared.iter().all(|share| share.account.is_none()));
        assert_eq!(
            (public.shortfall_usd, public.tranche_usd, public.fund_usd),
            (100, 20, 30)
        );
        assert_eq!(
            public.shared.iter().map(|s| s.usd).collect::<Vec<_>>(),
            [40, 5]
        );

        let covered = record_view(&record, user(1), false);
        assert_eq!(covered.account, Some(user(1).principal()));
        assert!(covered.shared.iter().all(|share| share.account.is_none()));

        let sharer = record_view(&record, user(2), false);
        assert_eq!(sharer.account, None);
        assert_eq!(sharer.shared[0].account, Some(user(2).principal()));
        assert_eq!(sharer.shared[1].account, None);

        let controller = record_view(&record, user(9), true);
        assert_eq!(controller.account, Some(user(1).principal()));
        assert!(controller
            .shared
            .iter()
            .all(|share| share.account.is_some()));
    }
}
