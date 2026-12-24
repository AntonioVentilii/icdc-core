//! A transfer whose answer was lost is found in the history of each kind of
//! ledger the clearing reads: an ICRC-3 ledger and the ICP ledger, with the
//! block already moved to an archive.

use core::time::Duration;

use candid::{encode_one, CandidType, Nat, Principal};
use clearing::{
    api::collateral::{
        errors::{DepositCollateralError, WithdrawCollateralError},
        params::{DepositCollateralParams, WithdrawCollateralParams},
        results::{DepositCollateralResult, WithdrawCollateralResult},
    },
    types::{
        payment::PendingReason,
        user::{DepositId, WithdrawalId},
    },
};
use hex::encode;
use icrc_ledger_types::{
    icrc1::{
        account::Account,
        transfer::{TransferArg, TransferError},
    },
    icrc2::approve::{ApproveArgs, ApproveError},
};
use serde::Deserialize;
use sha2::{Digest as _, Sha224};
use shared::types::{asset::errors::AssetError, BalanceDomain};

use crate::utils::{
    balances::{ledger_balance, settlement_balance},
    pic_canister::{PicCanister, PicCanisterBuilder},
    test_environment::{
        test_user, ArchiveOptions, FeatureFlags, ICRC1Account, LedgerArg, LedgerInitArg, TestSetup,
    },
    trade_helper::{SetupIcrcAsset, TradeHelperTrait as _},
    PicCanisterTrait,
};

/// The asset the ledger under test is registered as.
const ASSET: &str = "HIST";
const FEE: u64 = 10_000;
const FUNDED: u64 = 1_000_000_000_000;
/// Blocks a ledger keeps before it moves the oldest to an archive.
const ARCHIVE_TRIGGER: u64 = 20;
const BLOCKS_PER_ARCHIVING: u64 = 10;
const ARCHIVE_CYCLES: u64 = 5_000_000_000_000;
const LEDGER_CYCLES: u128 = 50_000_000_000_000;

#[derive(Clone, Copy, Debug)]
enum Ledger {
    /// The ICRC-1 ledger of the ledger suite: history through ICRC-3.
    Icrc,
    /// The ICP ledger: history through `query_blocks`.
    Icp,
}

#[derive(CandidType)]
struct IcpTokens {
    e8s: u64,
}

#[derive(CandidType)]
struct IcpArchiveOptions {
    trigger_threshold: u64,
    num_blocks_to_archive: u64,
    controller_id: Principal,
    cycles_for_archive_creation: Option<u64>,
}

#[derive(CandidType)]
struct IcpInitArgs {
    minting_account: String,
    initial_values: Vec<(String, IcpTokens)>,
    archive_options: Option<IcpArchiveOptions>,
    send_whitelist: Vec<Principal>,
    transfer_fee: Option<IcpTokens>,
    token_symbol: Option<String>,
    token_name: Option<String>,
    feature_flags: Option<FeatureFlags>,
}

#[derive(CandidType)]
enum IcpLedgerPayload {
    Init(IcpInitArgs),
}

#[derive(CandidType, Deserialize)]
struct IcpArchive {
    canister_id: Principal,
}

#[derive(CandidType, Deserialize)]
struct IcpArchives {
    archives: Vec<IcpArchive>,
}

#[derive(CandidType, Deserialize)]
struct IcrcArchive {
    canister_id: Principal,
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = u32::MAX;
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = if crc & 1 == 1 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

/// The ICP ledger's account identifier of `owner`'s default account, as the
/// text its init argument takes.
fn account_identifier(owner: Principal) -> String {
    let mut hasher = Sha224::new();
    hasher.update(b"\x0Aaccount-id");
    hasher.update(owner.as_slice());
    hasher.update([0_u8; 32]);
    let hash = hasher.finalize();
    let mut bytes = crc32(&hash).to_be_bytes().to_vec();
    bytes.extend_from_slice(&hash);
    encode(bytes)
}

fn wallet(owner: Principal) -> Account {
    Account {
        owner,
        subaccount: None,
    }
}

struct Fixture {
    env: TestSetup,
    kind: Ledger,
    user: Principal,
}

impl Fixture {
    fn new(kind: Ledger) -> Self {
        let mut env = TestSetup::default();
        let user = test_user(54);
        let ledger = match kind {
            Ledger::Icrc => deploy_icrc_ledger(&env, user),
            Ledger::Icp => deploy_icp_ledger(&env, user),
        };
        let ledger_id = ledger.canister_id();
        env.ledgers.insert(ASSET.to_owned(), ledger);
        env.setup_icrc_asset(SetupIcrcAsset {
            asset_id: ASSET,
            ledger_id,
            price_usd_value: 10_000_000,
            price_decimals: 6,
            haircut_bps: 0,
            latest_transfer_fee: Some(u128::from(FEE)),
            allowed_balance_domains: vec![BalanceDomain::Settlement],
        });
        Self { env, kind, user }
    }

    fn ledger(&self) -> &PicCanister {
        &self.env.ledgers[ASSET]
    }

    fn withdraw(&self, withdrawal_id: &str, amount: u128) -> WithdrawCollateralResult {
        self.env
            .clearing
            .update(
                self.user,
                "withdraw_collateral",
                (WithdrawCollateralParams {
                    amount: Nat::from(amount),
                    asset_id: ASSET.to_owned(),
                    withdrawal_id: WithdrawalId(withdrawal_id.to_owned()),
                    domain: Some(BalanceDomain::Settlement),
                },),
            )
            .unwrap()
    }

    fn approve(&self, amount: u128) {
        let approved: Result<Nat, ApproveError> = self
            .ledger()
            .update(
                self.user,
                "icrc2_approve",
                (ApproveArgs {
                    from_subaccount: None,
                    spender: wallet(self.env.clearing.canister_id()),
                    amount: Nat::from(amount),
                    expected_allowance: None,
                    expires_at: None,
                    fee: None,
                    memo: None,
                    created_at_time: None,
                },),
            )
            .unwrap();
        approved.expect("approve failed");
    }

    fn deposit(&self, deposit_id: &str, amount: u128) -> DepositCollateralResult {
        self.env
            .clearing
            .update(
                self.user,
                "deposit_collateral",
                (DepositCollateralParams {
                    amount: Nat::from(amount),
                    asset_id: ASSET.to_owned(),
                    deposit_id: DepositId(deposit_id.to_owned()),
                    domain: Some(BalanceDomain::Settlement),
                },),
            )
            .unwrap()
    }

    /// A withdrawal whose transfer failed in transit while the ledger was
    /// unreachable; the ledger is reachable again when this returns.
    fn withdrawal_with_unknown_outcome(&self, withdrawal_id: &str, amount: u128) {
        self.env.stop_ledger(ASSET);
        let res = self.withdraw(withdrawal_id, amount);
        assert!(
            matches!(
                res,
                WithdrawCollateralResult::Err(WithdrawCollateralError::TransferUnresolved(
                    PendingReason::OutcomeUnknown { .. }
                ))
            ),
            "{:?}: got {res:?}",
            self.kind
        );
        self.env.start_ledger(ASSET);
    }

    /// Adds `count` blocks to the ledger: small transfers between two
    /// bystanders' accounts.
    fn add_blocks(&self, count: u64) {
        for _ in 0..count {
            let sent: Result<Nat, TransferError> = self
                .ledger()
                .update(
                    self.user,
                    "icrc1_transfer",
                    (TransferArg {
                        from_subaccount: None,
                        to: wallet(test_user(55)),
                        amount: Nat::from(1_u8),
                        fee: None,
                        memo: None,
                        created_at_time: None,
                    },),
                )
                .unwrap();
            sent.expect("a bystander transfer failed");
        }
    }

    fn archive_count(&self) -> usize {
        match self.kind {
            Ledger::Icrc => {
                let archives: Vec<IcrcArchive> = self
                    .ledger()
                    .query(self.env.controller, "archives", ())
                    .unwrap();
                archives.len()
            }
            Ledger::Icp => {
                let archives: IcpArchives = self
                    .ledger()
                    .query(self.env.controller, "archives", ())
                    .unwrap();
                archives.archives.len()
            }
        }
    }
}

fn deploy_icrc_ledger(env: &TestSetup, funded: Principal) -> PicCanister {
    let arg = LedgerArg::Init(LedgerInitArg {
        token_symbol: ASSET.to_owned(),
        token_name: "History".to_owned(),
        transfer_fee: Nat::from(FEE),
        decimals: Some(8),
        metadata: vec![],
        feature_flags: Some(FeatureFlags { icrc2: true }),
        minting_account: ICRC1Account {
            owner: env.controller,
            subaccount: None,
        },
        initial_balances: vec![(
            ICRC1Account {
                owner: funded,
                subaccount: None,
            },
            Nat::from(FUNDED),
        )],
        archive_options: ArchiveOptions {
            num_blocks_to_archive: BLOCKS_PER_ARCHIVING,
            trigger_threshold: ARCHIVE_TRIGGER,
            controller_id: env.controller,
            cycles_for_archive_creation: Some(ARCHIVE_CYCLES),
        },
    });
    deploy(env, "icrc_history_ledger", "target/ic/ledger.wasm", arg)
}

fn deploy_icp_ledger(env: &TestSetup, funded: Principal) -> PicCanister {
    let arg = IcpLedgerPayload::Init(IcpInitArgs {
        minting_account: account_identifier(env.controller),
        initial_values: vec![(account_identifier(funded), IcpTokens { e8s: FUNDED })],
        archive_options: Some(IcpArchiveOptions {
            trigger_threshold: ARCHIVE_TRIGGER,
            num_blocks_to_archive: BLOCKS_PER_ARCHIVING,
            controller_id: env.controller,
            cycles_for_archive_creation: Some(ARCHIVE_CYCLES),
        }),
        send_whitelist: vec![],
        transfer_fee: Some(IcpTokens { e8s: FEE }),
        token_symbol: Some(ASSET.to_owned()),
        token_name: Some("History".to_owned()),
        feature_flags: Some(FeatureFlags { icrc2: true }),
    });
    deploy(env, "icp_history_ledger", "target/ic/icp_ledger.wasm", arg)
}

fn deploy(env: &TestSetup, name: &str, wasm: &str, arg: impl CandidType) -> PicCanister {
    let mut builder = PicCanisterBuilder::new(name);
    builder.wasm_path = PicCanister::workspace_dir()
        .join(wasm)
        .to_string_lossy()
        .to_string();
    builder.arg = encode_one(arg).unwrap();
    builder.cycles = LEDGER_CYCLES;
    builder.controllers = Some(vec![env.controller]);
    builder.deploy_to(&env.pic.clone())
}

/// The transfer went through, its answer never reached the clearing, and by
/// the time the clearing looks, the ledger has moved the block to an archive
/// and would refuse the same transfer as too old. The history still holds it:
/// the withdrawal is recorded as paid, nothing is given back, nothing is sent
/// a second time.
fn a_lost_answer_is_found_in_an_archived_block(kind: Ledger) {
    let fixture = Fixture::new(kind);
    let (env, user) = (&fixture.env, fixture.user);
    let deposit = 1_000_000_000_u128;
    let withdrawal = 100_000_000_u128;
    env.deposit_collateral(user, ASSET, Nat::from(deposit), None);
    env.pic.tick();
    let wallet_before = ledger_balance(env, ASSET, wallet(user));

    fixture.withdrawal_with_unknown_outcome("lost_answer", withdrawal);
    let before_the_answer = env.remember_clearing();

    let res = fixture.withdraw("lost_answer", withdrawal);
    assert!(
        matches!(res, WithdrawCollateralResult::Ok),
        "{kind:?}: got {res:?}"
    );
    env.forget_since(&before_the_answer);

    // Enough later blocks for the ledger to archive the one of the transfer.
    let churn = 3 * ARCHIVE_TRIGGER;
    fixture.add_blocks(churn);
    for _ in 0..10 {
        env.pic.tick();
    }
    assert!(
        fixture.archive_count() > 0,
        "{kind:?}: the ledger must have archived blocks"
    );
    let wallet_after = wallet_before + withdrawal - u128::from(churn) * (1 + u128::from(FEE));
    assert_eq!(ledger_balance(env, ASSET, wallet(user)), wallet_after);
    env.pic.advance_time(Duration::from_hours(25));

    for _ in 0..2 {
        let res = fixture.withdraw("lost_answer", withdrawal);
        assert!(
            matches!(res, WithdrawCollateralResult::Ok),
            "{kind:?}: got {res:?}"
        );
    }
    assert_eq!(
        ledger_balance(env, ASSET, wallet(user)),
        wallet_after,
        "{kind:?}: the transfer must not be sent a second time"
    );
    assert_eq!(
        settlement_balance(env, user, ASSET),
        deposit - withdrawal,
        "{kind:?}: a paid withdrawal must not be given back"
    );
}

/// The transfer never reached the ledger. Past the window the ledger refuses
/// it as too old, and its history, archives included, does not hold it: the
/// reserved amount is given back and the plan ends.
fn a_transfer_the_history_does_not_hold_is_given_back(kind: Ledger) {
    let fixture = Fixture::new(kind);
    let (env, user) = (&fixture.env, fixture.user);
    let deposit = 1_000_000_000_u128;
    let withdrawal = 100_000_000_u128;
    env.deposit_collateral(user, ASSET, Nat::from(deposit), None);
    env.pic.tick();

    fixture.withdrawal_with_unknown_outcome("never_sent", withdrawal);
    assert_eq!(settlement_balance(env, user, ASSET), deposit - withdrawal);
    fixture.add_blocks(3 * ARCHIVE_TRIGGER);
    for _ in 0..10 {
        env.pic.tick();
    }
    assert!(fixture.archive_count() > 0, "{kind:?}");
    let wallet_before = ledger_balance(env, ASSET, wallet(user));
    env.pic.advance_time(Duration::from_hours(25));

    let res = fixture.withdraw("never_sent", withdrawal);

    assert!(
        matches!(
            &res,
            WithdrawCollateralResult::Err(WithdrawCollateralError::Asset(
                AssetError::TransferExpired { method }
            )) if method == "icrc1_transfer"
        ),
        "{kind:?}: got {res:?}"
    );
    assert_eq!(settlement_balance(env, user, ASSET), deposit);
    assert_eq!(ledger_balance(env, ASSET, wallet(user)), wallet_before);
}

/// A deposit is a transfer the clearing makes as a spender. Its answer is
/// lost; the history holds the transfer with the clearing as its spender, so
/// the deposit is credited once and nothing is pulled a second time.
fn a_deposit_whose_answer_was_lost_is_credited_once(kind: Ledger) {
    let fixture = Fixture::new(kind);
    let (env, user) = (&fixture.env, fixture.user);
    let earlier = 100_000_000_u128;
    let amount = 500_000_000_u128;
    env.deposit_collateral(user, ASSET, Nat::from(earlier), None);
    env.pic.tick();
    fixture.approve(10 * amount);

    env.stop_ledger(ASSET);
    let res = fixture.deposit("dep", amount);
    assert!(
        matches!(
            res,
            DepositCollateralResult::Err(DepositCollateralError::TransferUnresolved(
                PendingReason::OutcomeUnknown { .. }
            ))
        ),
        "{kind:?}: got {res:?}"
    );
    env.start_ledger(ASSET);
    let before_the_answer = env.remember_clearing();
    let wallet_before = ledger_balance(env, ASSET, wallet(user));

    let res = fixture.deposit("dep", amount);
    assert!(
        matches!(res, DepositCollateralResult::Ok),
        "{kind:?}: got {res:?}"
    );
    let wallet_after = ledger_balance(env, ASSET, wallet(user));
    assert_eq!(wallet_after, wallet_before - amount - u128::from(FEE));
    env.forget_since(&before_the_answer);
    assert_eq!(settlement_balance(env, user, ASSET), earlier);

    for _ in 0..2 {
        let res = fixture.deposit("dep", amount);
        assert!(
            matches!(res, DepositCollateralResult::Ok),
            "{kind:?}: got {res:?}"
        );
    }
    assert_eq!(settlement_balance(env, user, ASSET), earlier + amount);
    assert_eq!(
        ledger_balance(env, ASSET, wallet(user)),
        wallet_after,
        "{kind:?}: the deposit must not be pulled a second time"
    );
}

#[test]
fn an_icrc3_ledger_finds_a_deposit_whose_answer_was_lost() {
    a_deposit_whose_answer_was_lost_is_credited_once(Ledger::Icrc);
}

#[test]
fn the_icp_ledger_finds_a_deposit_whose_answer_was_lost() {
    a_deposit_whose_answer_was_lost_is_credited_once(Ledger::Icp);
}

#[test]
fn an_icrc3_ledger_finds_a_lost_answer_in_an_archived_block() {
    a_lost_answer_is_found_in_an_archived_block(Ledger::Icrc);
}

#[test]
fn the_icp_ledger_finds_a_lost_answer_in_an_archived_block() {
    a_lost_answer_is_found_in_an_archived_block(Ledger::Icp);
}

#[test]
fn an_icrc3_ledger_proves_a_transfer_did_not_happen() {
    a_transfer_the_history_does_not_hold_is_given_back(Ledger::Icrc);
}

#[test]
fn the_icp_ledger_proves_a_transfer_did_not_happen() {
    a_transfer_the_history_does_not_hold_is_given_back(Ledger::Icp);
}

/// What the check that never sends relies on, on the ICP ledger too: a
/// transfer created before the deduplication window is called too old
/// whatever the account holds.
#[test]
fn the_icp_ledger_calls_an_old_transfer_too_old_whatever_the_balance() {
    let fixture = Fixture::new(Ledger::Icp);
    let env = &fixture.env;
    let empty = Principal::from_slice(&[201, 7, 7]);
    let created_at_time = env.pic.get_time().as_nanos_since_unix_epoch();
    let send = || -> Result<Nat, TransferError> {
        fixture
            .ledger()
            .update(
                empty,
                "icrc1_transfer",
                (TransferArg {
                    from_subaccount: None,
                    to: wallet(fixture.user),
                    amount: Nat::from(1_u8),
                    fee: None,
                    memo: None,
                    created_at_time: Some(created_at_time),
                },),
            )
            .unwrap()
    };

    let inside = send();
    assert!(
        matches!(inside, Err(TransferError::InsufficientFunds { .. })),
        "got {inside:?}"
    );

    env.pic.advance_time(Duration::from_hours(25));
    env.pic.tick();
    let outside = send();
    assert!(
        matches!(outside, Err(TransferError::TooOld)),
        "got {outside:?}"
    );
}
