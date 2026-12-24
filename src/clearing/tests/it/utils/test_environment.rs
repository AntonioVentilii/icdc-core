use std::{
    collections::BTreeMap,
    fs,
    io::ErrorKind,
    path::PathBuf,
    sync::{Arc, OnceLock},
};

use candid::{de::IDLDeserialize, decode_one, encode_args, encode_one, CandidType, Nat, Principal};
use clearing::types::state::{Config, StableState};
use icrc_ledger_types::icrc2::approve::{ApproveArgs, ApproveError};
use pocket_ic::{
    common::rest::BlobCompression, CanisterInstallMode, ErrorCode, PocketIc, PocketIcBuilder,
    PocketIcState, RejectResponse,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use shared::types::{
    minter::{Config as MinterConfig, MinterArg},
    Asset, BalanceDomain, CollateralAssetConfig,
};

use crate::utils::{
    constants::{ICP_FEE, VUSD_ASSET_ID},
    mock::{CONTROLLER, NON_CONTROLLER},
    pic_canister::{PicCanister, PicCanisterBuilder, PicCanisterTrait as _},
    trade_helper::TradeHelperTrait as _,
};

#[derive(CandidType, Deserialize, Clone, Debug)]
pub enum MetadataValue {
    Nat(Nat),
    Int(i128),
    Text(String),
    Blob(Vec<u8>),
}

#[derive(CandidType, Deserialize, Clone, Debug)]
pub struct FeatureFlags {
    pub icrc2: bool,
}

#[derive(CandidType, Deserialize, Clone, Debug)]
pub struct ICRC1Account {
    pub owner: Principal,
    pub subaccount: Option<Vec<u8>>,
}

#[derive(CandidType, Deserialize, Clone, Debug)]
pub struct LedgerInitArg {
    pub token_symbol: String,
    pub token_name: String,
    pub transfer_fee: Nat,
    pub decimals: Option<u8>,
    pub metadata: Vec<(String, MetadataValue)>,
    pub feature_flags: Option<FeatureFlags>,
    pub minting_account: ICRC1Account,
    pub initial_balances: Vec<(ICRC1Account, Nat)>,
    pub archive_options: ArchiveOptions,
}

#[derive(CandidType, Deserialize, Clone, Debug)]
pub enum LedgerArg {
    Init(LedgerInitArg),
    Upgrade(Option<LedgerUpgradeArg>),
}

#[derive(CandidType, Deserialize, Clone, Debug)]
pub struct LedgerUpgradeArg {
    pub token_symbol: Option<String>,
    pub token_name: Option<String>,
    pub transfer_fee: Option<Nat>,
    pub decimals: Option<u8>,
    pub metadata: Option<Vec<(String, MetadataValue)>>,
    pub feature_flags: Option<FeatureFlags>,
}

#[derive(CandidType, Deserialize, Debug, Clone)]
pub struct ArchiveOptions {
    pub num_blocks_to_archive: u64,
    pub trigger_threshold: u64,
    pub controller_id: Principal,
    pub cycles_for_archive_creation: Option<u64>,
}

/// What the clearing knew at one moment (see [`TestSetup::remember_clearing`]).
pub struct ClearingMemory(Vec<u8>);

pub struct TestSetup {
    pub pic: Arc<PocketIc>,
    pub clearing: PicCanister,
    pub registry: PicCanister,
    pub minter: PicCanister,
    pub ledgers: BTreeMap<String, PicCanister>,
    pub user: Principal,
    pub controller: Principal,
}

/// Selects which non-essential ledger canisters to deploy in the test
/// environment. Each additional ledger requires extra canister installs,
/// so tests should opt in to only what they need.
#[derive(Clone, Copy, PartialEq, Eq)]
enum LedgerSet {
    /// `vUSD` ledger only.
    None,
    /// `vUSD` + `ICP` ledgers.
    Icp,
    /// `vUSD` + `ICP` + `ckUSDC` ledgers.
    All,
}

impl LedgerSet {
    fn deploys_icp(self) -> bool {
        matches!(self, Self::Icp | Self::All)
    }

    fn deploys_ckusdc(self) -> bool {
        matches!(self, Self::All)
    }

    /// Where the fixture for this set is saved. A fixed path under
    /// `target/` rather than a temporary directory: the saved state lives in
    /// a `static`, which is never dropped, so a temporary directory would be
    /// left behind by every run. The path is per checkout, not per process:
    /// two runs of the integration tests at once in the same checkout would
    /// overwrite each other's fixtures (each worktree has its own `target/`).
    fn state_dir(self) -> PathBuf {
        let name = match self {
            Self::None => "default",
            Self::Icp => "with_icp",
            Self::All => "with_all_ledgers",
        };
        PicCanister::workspace_dir()
            .join("target/pocket-ic-fixtures")
            .join(name)
    }

    /// The fixture for this set, deployed by the first test that asks for
    /// it; the tests after it start from a copy.
    fn snapshot(self) -> &'static Snapshot {
        static NONE: OnceLock<Snapshot> = OnceLock::new();
        static ICP: OnceLock<Snapshot> = OnceLock::new();
        static ALL: OnceLock<Snapshot> = OnceLock::new();
        let cell = match self {
            Self::None => &NONE,
            Self::Icp => &ICP,
            Self::All => &ALL,
        };
        cell.get_or_init(|| Snapshot::take(self))
    }
}

/// A deployed fixture, saved once per test process. Deploying the canisters
/// costs seconds, while starting a `PocketIC` instance from saved state costs
/// a fraction of that, and each test still gets its own instance: the saved
/// state is only read, never written.
struct Snapshot {
    state: PocketIcState,
    clearing: Principal,
    registry: Principal,
    minter: Principal,
    ledgers: BTreeMap<String, Principal>,
    user: Principal,
    controller: Principal,
}

impl Snapshot {
    fn take(ledgers: LedgerSet) -> Self {
        let setup = TestSetup::deploy(ledgers);
        let ids = |canister: &PicCanister| canister.canister_id;
        let clearing = ids(&setup.clearing);
        let registry = ids(&setup.registry);
        let minter = ids(&setup.minter);
        let ledger_ids = setup
            .ledgers
            .iter()
            .map(|(asset_id, ledger)| (asset_id.clone(), ids(ledger)))
            .collect();
        let (user, controller) = (setup.user, setup.controller);
        let pic = setup.pic.clone();
        // The canisters hold the other references to the instance; it can
        // only hand over its state once this is the last one.
        drop(setup);
        let state = Arc::into_inner(pic)
            .expect("the fixture instance is still shared")
            .drop_and_take_state()
            .expect("the fixture instance was built without a state directory");
        Self {
            state,
            clearing,
            registry,
            minter,
            ledgers: ledger_ids,
            user,
            controller,
        }
    }

    fn restore(&self) -> TestSetup {
        let pic = Arc::new(
            PocketIcBuilder::new()
                .with_read_only_state(&self.state)
                .build(),
        );
        let canister = |canister_id| PicCanister {
            pic: pic.clone(),
            canister_id,
        };
        TestSetup {
            clearing: canister(self.clearing),
            registry: canister(self.registry),
            minter: canister(self.minter),
            ledgers: self
                .ledgers
                .iter()
                .map(|(asset_id, ledger_id)| (asset_id.clone(), canister(*ledger_id)))
                .collect(),
            user: self.user,
            controller: self.controller,
            pic,
        }
    }
}

impl Default for TestSetup {
    /// Minimal fixture: a single application subnet hosting the three
    /// application canisters (`clearing`, `registry`, `minter`) plus the
    /// `vUSD` ledger. Tests that need `ICP` or `ckUSDC` collateral
    /// ledgers should use [`TestSetup::with_icp`] or
    /// [`TestSetup::with_all_ledgers`] instead.
    fn default() -> Self {
        Self::build(LedgerSet::None)
    }
}

impl TestSetup {
    /// Fixture with `vUSD` + `ICP` ledgers.
    pub fn with_icp() -> Self {
        Self::build(LedgerSet::Icp)
    }

    /// Fixture with all supported collateral ledgers (`vUSD`, `ICP`,
    /// `ckUSDC`).
    pub fn with_all_ledgers() -> Self {
        Self::build(LedgerSet::All)
    }

    fn build(ledgers: LedgerSet) -> Self {
        ledgers.snapshot().restore()
    }

    /// Deploys a second clearing canister next to this fixture's and returns a view of the
    /// fixture whose `clearing` is the new one: same instance, registry, ledgers and
    /// principals, with the collateral this fixture registered. For the flows between two
    /// clearings; the helpers of [`TradeHelperTrait`](super::trade_helper::TradeHelperTrait)
    /// then act on the second clearing through the returned value.
    pub fn second_clearing(&self) -> Self {
        let canister = |canister: &PicCanister| PicCanister {
            pic: self.pic.clone(),
            canister_id: canister.canister_id,
        };
        let second = Self {
            pic: self.pic.clone(),
            clearing: deploy_clearing(
                &self.pic,
                self.controller,
                self.ledgers[VUSD_ASSET_ID].canister_id,
            ),
            registry: canister(&self.registry),
            minter: canister(&self.minter),
            ledgers: self
                .ledgers
                .iter()
                .map(|(asset_id, ledger)| (asset_id.clone(), canister(ledger)))
                .collect(),
            user: self.user,
            controller: self.controller,
        };
        second
            .clearing
            .update::<(), _>(
                self.controller,
                "set_registry_canister",
                (self.registry.canister_id,),
            )
            .expect("Failed to link registry");
        second.setup_vusd();
        if self.ledgers.contains_key("ICP") {
            second.setup_icp();
        }
        if self.ledgers.contains_key("ckUSDC") {
            second.setup_ckusdc();
        }
        second
    }

    /// Lets the clearing move up to `amount` of `asset_id` out of the wallet of `user`.
    pub fn approve_clearing(&self, user: Principal, asset_id: &str, amount: impl Into<Nat>) {
        let approved: Result<Nat, ApproveError> = self.ledgers[asset_id]
            .update(
                user,
                "icrc2_approve",
                (ApproveArgs {
                    from_subaccount: None,
                    spender: self.clearing.canister_id().into(),
                    amount: amount.into(),
                    expected_allowance: None,
                    expires_at: None,
                    fee: None,
                    memo: None,
                    created_at_time: None,
                },),
            )
            .unwrap();
        approved.expect("approve failed");
        self.pic.tick();
    }

    /// Makes the ledger of `asset_id` unreachable: a call to it fails in
    /// transit, so its caller cannot tell what happened.
    pub fn stop_ledger(&self, asset_id: &str) {
        self.pic
            .stop_canister(self.ledgers[asset_id].canister_id(), Some(self.controller))
            .expect("stopping the ledger failed");
    }

    /// Makes the ledger of `asset_id` reachable again.
    pub fn start_ledger(&self, asset_id: &str) {
        self.pic
            .start_canister(self.ledgers[asset_id].canister_id(), Some(self.controller))
            .expect("starting the ledger failed");
    }

    fn clearing_wasm() -> Vec<u8> {
        fs::read(PicCanister::cargo_wasm_path("clearing")).unwrap()
    }

    /// Installs code, waiting out the subnet's limit on installs in quick succession: how many
    /// rounds that takes is the subnet's choice, so it retries a round at a time, with a bound.
    fn install(&self, attempt: impl Fn() -> Result<(), RejectResponse>) {
        for _ in 0..200 {
            match attempt() {
                Ok(()) => return,
                Err(e) if e.error_code == ErrorCode::CanisterInstallCodeRateLimited => {
                    self.pic.tick();
                }
                Err(e) => panic!("install failed: {e:?}"),
            }
        }
        panic!("install still rate limited");
    }

    /// An ordinary upgrade of the clearing: `pre_upgrade` saves the state, `post_upgrade`
    /// restores it.
    pub fn upgrade_clearing(&self) {
        self.install(|| {
            self.pic.upgrade_canister(
                self.clearing.canister_id(),
                Self::clearing_wasm(),
                encode_args(()).unwrap(),
                Some(self.controller),
            )
        });
    }

    /// Rewrites the state the clearing saved and restores it: an upgrade saves it, `edit`
    /// changes it, and a second upgrade that skips `pre_upgrade` reads it back. This is how a
    /// test writes a state no call of the canister can produce.
    pub fn rewrite_clearing_state(&self, edit: impl FnOnce(&mut StableState)) {
        let pic = &self.pic;
        let clearing = self.clearing.canister_id();
        let controller = Some(self.controller);
        self.upgrade_clearing();

        let saved = pic.get_stable_memory(clearing);
        // The state is one Candid value at the start of stable memory; the rest of the last
        // page is padding, so the bytes are not checked to end with the value.
        let mut state: StableState = IDLDeserialize::new(&saved).unwrap().get_value().unwrap();
        edit(&mut state);
        pic.set_stable_memory(
            clearing,
            encode_args((state,)).unwrap(),
            BlobCompression::NoCompression,
        );

        let wasm = Self::clearing_wasm();
        pic.clear_chunk_store(clearing, controller).unwrap();
        let chunks = wasm
            .chunks(1 << 20)
            .map(|chunk| {
                pic.upload_chunk(clearing, controller, chunk.to_vec())
                    .unwrap()
            })
            .collect::<Vec<_>>();
        let digest = Sha256::digest(&wasm).to_vec();
        self.install(|| {
            pic.install_chunked_canister(
                clearing,
                controller,
                upgrade_skipping_pre_upgrade(),
                clearing,
                chunks.clone(),
                digest.clone(),
                encode_args(()).unwrap(),
            )
        });
    }

    /// Records what the clearing knows now, to go back to with
    /// [`Self::forget_since`].
    pub fn remember_clearing(&self) -> ClearingMemory {
        let snapshot = self
            .pic
            .take_canister_snapshot(self.clearing.canister_id(), Some(self.controller), None)
            .expect("taking a snapshot of the clearing failed");
        ClearingMemory(snapshot.id)
    }

    /// Puts the clearing back to what it knew at `memory`, while the ledgers
    /// keep everything that happened since: the clearing as it would be had
    /// the answers to the calls it made in between never reached it.
    pub fn forget_since(&self, memory: &ClearingMemory) {
        let clearing = self.clearing.canister_id();
        self.pic
            .stop_canister(clearing, Some(self.controller))
            .expect("stopping the clearing failed");
        self.pic
            .load_canister_snapshot(clearing, Some(self.controller), memory.0.clone())
            .expect("loading the snapshot of the clearing failed");
        self.pic
            .start_canister(clearing, Some(self.controller))
            .expect("starting the clearing failed");
    }

    fn deploy(ledgers: LedgerSet) -> Self {
        // Every canister lives on this one subnet, under the ID PocketIC
        // assigns. A mainnet canister ID would make PocketIC add the subnet
        // that owns it on mainnet (NNS, fiduciary, another application
        // subnet), and every extra subnet slows each round of every test.
        let state_dir = ledgers.state_dir();
        match fs::remove_dir_all(&state_dir) {
            Err(e) if e.kind() != ErrorKind::NotFound => {
                panic!("failed to clear {}: {e}", state_dir.display())
            }
            _ => {}
        }
        fs::create_dir_all(&state_dir).unwrap();
        let pic = Arc::new(
            PocketIcBuilder::new()
                .with_application_subnet()
                .with_state(PocketIcState::new_from_path(state_dir))
                .build(),
        );

        let controller = Principal::from_text(CONTROLLER).unwrap();
        let user = Principal::from_text(NON_CONTROLLER).unwrap();

        let registry = PicCanisterBuilder::new("registry")
            .with_controllers(vec![controller])
            .deploy_to(&pic);

        // Created before the clearing because its init argument names the
        // ledger; the ledger is installed once the clearing exists, since
        // the clearing controls it.
        let internal_ledger_id = pic.create_canister();
        let clearing = deploy_clearing(&pic, controller, internal_ledger_id);

        let vusd_ledger =
            deploy_vusd_ledger(&pic, internal_ledger_id, controller, clearing.canister_id());

        let minter_config = MinterConfig {
            ledger_canister: internal_ledger_id,
            authorized_callers: vec![controller, clearing.canister_id()],
        };

        let minter = PicCanisterBuilder::new("minter")
            .with_arg(encode_one(MinterArg::Init(minter_config)).unwrap())
            .with_controllers(vec![controller])
            .deploy_to(&pic);

        clearing
            .update::<(), _>(
                controller,
                "set_registry_canister",
                (registry.canister_id(),),
            )
            .expect("Failed to link registry");

        let mut ledger_map = BTreeMap::new();
        ledger_map.insert(VUSD_ASSET_ID.to_owned(), vusd_ledger);

        if ledgers.deploys_icp() {
            let icp_ledger = deploy_icp_ledger(&pic, controller);
            ledger_map.insert("ICP".to_owned(), icp_ledger);
        }

        if ledgers.deploys_ckusdc() {
            let ckusdc_ledger = deploy_ckusdc_ledger(&pic, controller);
            ledger_map.insert("ckUSDC".to_owned(), ckusdc_ledger);
        }

        let setup = Self {
            pic,
            clearing,
            registry,
            minter,
            ledgers: ledger_map,
            user,
            controller,
        };

        setup.setup_vusd();
        if ledgers.deploys_icp() {
            setup.setup_icp();
        }
        if ledgers.deploys_ckusdc() {
            setup.setup_ckusdc();
        }

        setup
    }
}

/// Deploys a clearing canister whose internal accounting ledger is `internal_ledger_id`.
fn deploy_clearing(
    pic: &Arc<PocketIc>,
    controller: Principal,
    internal_ledger_id: Principal,
) -> PicCanister {
    let config = Config {
        insurance_fund_fee_ratio: 10,
        protocol_fee_ratio: 5,
        evm_rpc: Principal::anonymous(),
        signer_canister: Principal::anonymous(),
        internal_ledger: CollateralAssetConfig {
            asset_id: VUSD_ASSET_ID.to_owned(),
            asset: Asset::Icrc(internal_ledger_id),
            symbol: VUSD_ASSET_ID.to_owned(),
            decimals: 8,
            is_enabled: true,
            oracle_id: None,
            allowed_balance_domains: vec![BalanceDomain::Settlement, BalanceDomain::Playground],
        },
        version: 1,
    };

    PicCanisterBuilder::new("clearing")
        .with_controllers(vec![controller])
        .with_arg(encode_one(config).unwrap())
        .deploy_to(pic)
}

fn standard_initial_balances() -> Vec<(ICRC1Account, Nat)> {
    (54_u8..=58)
        .map(|id| {
            (
                ICRC1Account {
                    owner: test_user(id),
                    subaccount: None,
                },
                Nat::from(1_000_000_000_000_000_u64),
            )
        })
        .collect()
}

fn standard_archive_options(controller: Principal) -> ArchiveOptions {
    ArchiveOptions {
        num_blocks_to_archive: 1000,
        trigger_threshold: 2000,
        controller_id: controller,
        cycles_for_archive_creation: None,
    }
}

fn deploy_vusd_ledger(
    pic: &Arc<PocketIc>,
    ledger_id: Principal,
    controller: Principal,
    clearing_id: Principal,
) -> PicCanister {
    let ledger_arg = LedgerArg::Init(LedgerInitArg {
        token_symbol: VUSD_ASSET_ID.to_owned(),
        token_name: "Virtual USD".to_owned(),
        transfer_fee: Nat::from(100_000_u64),
        decimals: Some(8),
        metadata: vec![],
        feature_flags: Some(FeatureFlags { icrc2: true }),
        minting_account: ICRC1Account {
            owner: controller,
            subaccount: None,
        },
        initial_balances: standard_initial_balances(),
        archive_options: standard_archive_options(controller),
    });

    PicCanisterBuilder::downloaded("ledger.wasm")
        .with_arg(encode_one(ledger_arg).unwrap())
        .with_controllers(vec![controller, clearing_id])
        .with_canister(ledger_id)
        .deploy_to(pic)
}

fn deploy_icp_ledger(pic: &Arc<PocketIc>, controller: Principal) -> PicCanister {
    let icp_ledger_arg = LedgerArg::Init(LedgerInitArg {
        token_symbol: "ICP".to_owned(),
        token_name: "Internet Computer".to_owned(),
        transfer_fee: Nat::from(ICP_FEE),
        decimals: Some(8),
        metadata: vec![],
        feature_flags: Some(FeatureFlags { icrc2: true }),
        minting_account: ICRC1Account {
            owner: controller,
            subaccount: None,
        },
        initial_balances: standard_initial_balances(),
        archive_options: standard_archive_options(controller),
    });

    PicCanisterBuilder::downloaded("ledger.wasm")
        .with_arg(encode_one(icp_ledger_arg).unwrap())
        .with_controllers(vec![controller])
        .deploy_to(pic)
}

fn deploy_ckusdc_ledger(pic: &Arc<PocketIc>, controller: Principal) -> PicCanister {
    let ckusdc_ledger_arg = LedgerArg::Init(LedgerInitArg {
        token_symbol: "ckUSDC".to_owned(),
        token_name: "Chain-key USDC".to_owned(),
        transfer_fee: Nat::from(10_u64),
        decimals: Some(6),
        metadata: vec![],
        feature_flags: Some(FeatureFlags { icrc2: true }),
        minting_account: ICRC1Account {
            owner: controller,
            subaccount: None,
        },
        initial_balances: vec![(
            ICRC1Account {
                owner: test_user(54),
                subaccount: None,
            },
            Nat::from(1_000_000_000_u64),
        )],
        archive_options: standard_archive_options(controller),
    });

    PicCanisterBuilder::downloaded("ledger.wasm")
        .with_arg(encode_one(ckusdc_ledger_arg).unwrap())
        .with_controllers(vec![controller])
        .deploy_to(pic)
}

/// Deploys a ledger whose minting account is `minting_account`, so a transfer
/// that principal sends mints.
pub fn deploy_ledger_minted_by(env: &TestSetup, minting_account: Principal) -> PicCanister {
    let ledger_arg = LedgerArg::Init(LedgerInitArg {
        token_symbol: "MINT".to_owned(),
        token_name: "Minted".to_owned(),
        transfer_fee: Nat::from(10_u64),
        decimals: Some(8),
        metadata: vec![],
        feature_flags: Some(FeatureFlags { icrc2: true }),
        minting_account: ICRC1Account {
            owner: minting_account,
            subaccount: None,
        },
        initial_balances: vec![],
        archive_options: standard_archive_options(env.controller),
    });

    PicCanisterBuilder::downloaded("ledger.wasm")
        .with_arg(encode_one(ledger_arg).unwrap())
        .with_controllers(vec![env.controller])
        .deploy_to(&env.pic)
}

pub fn test_user(id: u8) -> Principal {
    Principal::from_slice(&[id, 1, 1])
}

/// The install mode of an upgrade that does not run `pre_upgrade`. `PocketIC` exports the mode
/// but not the record inside it, so it is built from its Candid form.
fn upgrade_skipping_pre_upgrade() -> CanisterInstallMode {
    #[derive(CandidType, Serialize)]
    struct Flags {
        skip_pre_upgrade: Option<bool>,
    }
    #[derive(CandidType, Serialize)]
    enum Mode {
        #[serde(rename = "upgrade")]
        Upgrade(Option<Flags>),
    }
    let mode = Mode::Upgrade(Some(Flags {
        skip_pre_upgrade: Some(true),
    }));
    decode_one(&encode_one(mode).unwrap()).unwrap()
}
