use candid::{decode_one, encode_one, Nat, Principal};
use clearing::{
    api::{
        admin::{
            params::{
                RegisterIcrcAssetParams, UpdateAssetMetricsParams, UpdateCollateralAssetParams,
            },
            results::RegisterIcrcAssetResult,
        },
        collateral::{params::DepositCollateralParams, results::DepositCollateralResult},
        trade::{params::SubmitLimitOrderParams, results::SubmitMatchedTradeResult},
    },
    types::{
        trade::{OrderId, Side},
        user::DepositId,
    },
};
use icrc_ledger_types::icrc2::approve::ApproveArgs;
use shared::types::{
    engine::{
        EngineId, EngineResult, EngineRole, GrantEngineRoleParams, RegisterEngineParams,
        RegisterEngineResult,
    },
    evm::NativeEvmAsset,
    series::{AddSeriesParams, AddSeriesResult, ForkSeriesParams},
    Asset, AssetMetrics, BalanceDomain, CollateralAssetConfig, DecimalValue, Description, Outcome,
    OutcomeId, PayoffType, PayoutUnit, Price, Resolution, SeriesId, TradingAccess,
};

use super::{
    constants::VUSD_ASSET_ID, pic_canister::PicCanisterTrait as _, test_environment::TestSetup,
};

/// Default expiry for test series, so series created through the plain helpers
/// are never accidentally expired.
///
/// `PocketIC`'s clock tracks wall time, so this must stay ahead of it. `9e18` ns
/// is ~year 2255, chosen to outlast the project rather than the ~2033 that the
/// old `2e18` literal would have hit, which was close enough to eventually turn
/// into a spurious suite-wide failure.
const DEFAULT_TEST_EXPIRY_NS: u64 = 9_000_000_000_000_000_000;

/// Arguments for [`TradeHelperTrait::setup_icrc_asset`] (keeps call sites readable for clippy).
pub struct SetupIcrcAsset<'a> {
    pub asset_id: &'a str,
    pub ledger_id: Principal,
    pub price_usd_value: u128,
    pub price_decimals: u8,
    pub haircut_bps: u16,
    pub latest_transfer_fee: Option<u128>,
    pub allowed_balance_domains: Vec<BalanceDomain>,
}

pub trait TradeHelperTrait {
    fn setup_vusd(&self);
    fn setup_icp(&self);
    fn setup_ckusdc(&self);
    fn deposit_collateral(
        &self,
        user: Principal,
        asset_id: &str,
        amount: Nat,
        domain: Option<BalanceDomain>,
    );
    fn add_binary_series(
        &self,
        underlying: &str,
        strike_value: u128,
        balance_domain: BalanceDomain,
    ) -> SeriesId;
    /// Registers a `Linear` (forward/NDF/future) series with the given
    /// settlement cap (6-decimal value), returning its id.
    fn add_linear_series(
        &self,
        underlying: &str,
        settlement_cap_value: u128,
        balance_domain: BalanceDomain,
    ) -> SeriesId;
    /// Registers a binary series whose trading window opens `opens_in_ns` after
    /// the current `PocketIC` time.
    ///
    /// The offset is relative because `add_series` rejects a start at or before
    /// the registry's `now`, and `PocketIC`'s clock is not a fixed constant.
    /// Registers a `Call` or `Put` series on `underlying` with the given strike
    /// (6-decimal value) in the Settlement domain, returning its id.
    fn add_option_series(
        &self,
        payoff_type: PayoffType,
        underlying: &str,
        strike_value: u128,
    ) -> SeriesId;
    /// Registers a categorical series with one outcome per name.
    fn add_categorical_series(&self, underlying: &str, outcomes: &[&str]) -> SeriesId;
    fn add_scheduled_binary_series(
        &self,
        underlying: &str,
        strike_value: u128,
        balance_domain: BalanceDomain,
        opens_in_ns: u64,
    ) -> SeriesId;
    /// Registers a binary series whose trading window closed `expired_since_ns`
    /// before the current `PocketIC` time.
    ///
    /// `add_series` does not require `expiry_ns` to be in the future, so a
    /// past-expiry series can be registered directly.
    fn add_expired_binary_series(
        &self,
        underlying: &str,
        strike_value: u128,
        balance_domain: BalanceDomain,
        expired_since_ns: u64,
    ) -> SeriesId;
    /// Shared body of the constructors above; not called directly by tests.
    fn add_scheduled_binary_series_inner(
        &self,
        underlying: &str,
        strike_value: u128,
        balance_domain: BalanceDomain,
        start_ns: Option<u64>,
        expiry_ns: u64,
    ) -> SeriesId;
    fn setup_icrc_asset(&self, args: SetupIcrcAsset<'_>);
    fn setup_evm_asset(
        &self,
        asset_id: &str,
        symbol: &str,
        decimals: u8,
        price_usd_value: u128,
        price_decimals: u8,
        haircut_bps: u16,
    );
    fn submit_limit_order(
        &self,
        user: Principal,
        order_id: &str,
        series_id: SeriesId,
        side: Side,
        qty: i128,
        price_value: u128,
    ) -> SubmitMatchedTradeResult;
    fn register_engine(&self, name: &str, allowed_roles: Vec<EngineRole>) -> EngineId;
    fn grant_engine_role(&self, engine_id: &EngineId, principal: Principal, role: EngineRole);
    fn fork_binary_series(
        &self,
        caller: Principal,
        source_id: &SeriesId,
        trading_access: Vec<TradingAccess>,
        engine_id: Option<EngineId>,
    ) -> AddSeriesResult;
}

impl TradeHelperTrait for TestSetup {
    fn setup_vusd(&self) {
        // vUSD is already initialized in Config. We only need to set its price metrics.
        self.clearing
            .update::<(), _>(
                self.controller,
                "update_asset_metrics",
                (UpdateAssetMetricsParams {
                    asset_id: "vUSD".to_owned(),
                    metrics: AssetMetrics {
                        price_usd: DecimalValue::new(1_000_000, 6), // $1.00
                        latest_transfer_fee: Some(0),
                        haircut_bps: 0,
                        insurance_fee_ratio: None,
                        protocol_fee_ratio: None,
                        last_updated_ns: None,
                    },
                },),
            )
            .unwrap();
    }

    fn setup_icp(&self) {
        self.setup_icrc_asset(SetupIcrcAsset {
            asset_id: "ICP",
            ledger_id: self.ledgers["ICP"].canister_id(),
            price_usd_value: 15_000_000,
            price_decimals: 6,
            haircut_bps: 200, // 2% haircut
            latest_transfer_fee: Some(10_000),
            allowed_balance_domains: vec![BalanceDomain::Settlement, BalanceDomain::Playground],
        });
    }

    fn setup_ckusdc(&self) {
        self.setup_icrc_asset(SetupIcrcAsset {
            asset_id: "ckUSDC",
            ledger_id: self.ledgers["ckUSDC"].canister_id(),
            price_usd_value: 1_000_000,
            price_decimals: 6,
            haircut_bps: 100, // 1% haircut
            latest_transfer_fee: Some(10),
            allowed_balance_domains: vec![BalanceDomain::Settlement, BalanceDomain::Playground],
        });
    }

    fn deposit_collateral(
        &self,
        user: Principal,
        asset_id: &str,
        amount: Nat,
        domain: Option<BalanceDomain>,
    ) {
        assert!(
            asset_id != VUSD_ASSET_ID,
            "Manual vUSD deposits are prohibited by policy. Use other collateral assets in tests."
        );

        let ledger_canister = self
            .ledgers
            .get(asset_id)
            .expect("Ledger not found")
            .canister_id();

        // Approve (with buffer for fees)
        let approve_amount = amount.clone() + 100_000_u64;
        let approve_args = ApproveArgs {
            from_subaccount: None,
            spender: self.clearing.canister_id().into(),
            amount: approve_amount,
            expected_allowance: None,
            expires_at: None,
            fee: None,
            memo: None,
            created_at_time: None,
        };
        self.pic
            .update_call(
                ledger_canister,
                user,
                "icrc2_approve",
                encode_one(approve_args).unwrap(),
            )
            .unwrap();
        self.pic.tick();

        // Deposit
        let deposit_res: DepositCollateralResult = self
            .clearing
            .update(
                user,
                "deposit_collateral",
                (DepositCollateralParams {
                    deposit_id: DepositId(format!(
                        "dep_{}_{}_{:?}",
                        asset_id,
                        user,
                        self.pic.get_time()
                    )),
                    asset_id: asset_id.to_owned(),
                    amount,
                    domain,
                },),
            )
            .unwrap();

        match deposit_res {
            DepositCollateralResult::Ok => {}
            DepositCollateralResult::Err(err) => panic!("Deposit failed for {asset_id}: {err:?}"),
        }
    }

    fn add_binary_series(
        &self,
        underlying: &str,
        strike_value: u128,
        balance_domain: BalanceDomain,
    ) -> SeriesId {
        self.add_scheduled_binary_series_inner(
            underlying,
            strike_value,
            balance_domain,
            None,
            DEFAULT_TEST_EXPIRY_NS,
        )
    }

    fn add_scheduled_binary_series(
        &self,
        underlying: &str,
        strike_value: u128,
        balance_domain: BalanceDomain,
        opens_in_ns: u64,
    ) -> SeriesId {
        let now_ns = self.pic.get_time().as_nanos_since_unix_epoch();
        let start_ns = now_ns.checked_add(opens_in_ns).unwrap_or_else(|| {
            panic!("start_ns overflowed u64: now={now_ns} + opens_in_ns={opens_in_ns}")
        });
        self.add_scheduled_binary_series_inner(
            underlying,
            strike_value,
            balance_domain,
            Some(start_ns),
            DEFAULT_TEST_EXPIRY_NS,
        )
    }

    fn add_expired_binary_series(
        &self,
        underlying: &str,
        strike_value: u128,
        balance_domain: BalanceDomain,
        expired_since_ns: u64,
    ) -> SeriesId {
        let now_ns = self.pic.get_time().as_nanos_since_unix_epoch();
        let expiry_ns = now_ns.checked_sub(expired_since_ns).unwrap_or_else(|| {
            panic!("expiry_ns underflowed: now={now_ns} - expired_since_ns={expired_since_ns}")
        });
        self.add_scheduled_binary_series_inner(
            underlying,
            strike_value,
            balance_domain,
            None,
            expiry_ns,
        )
    }

    fn add_scheduled_binary_series_inner(
        &self,
        underlying: &str,
        strike_value: u128,
        balance_domain: BalanceDomain,
        start_ns: Option<u64>,
        expiry_ns: u64,
    ) -> SeriesId {
        let series_params = AddSeriesParams {
            resolution: Resolution::new("Resolved per oracle at expiry"),
            underlying: underlying.to_owned(),
            balance_domain,
            expiry_ns,
            start_ns,
            payoff_type: PayoffType::Binary,
            strike: Some(Price::new(strike_value, 6)),
            settlement_cap: None,
            price_precision: 6,
            payout_unit: PayoutUnit::usd(),
            oracle_source: "Chainlink".to_owned(),
            title: format!("{underlying} Binary"),
            description: Description::plain("Test"),
            outcomes: None,
            icon_url: None,
            banner_url: None,
            trading_access: vec![],
            engine_id: None,
            locale: None,
        };

        let res_bytes = self
            .pic
            .update_call(
                self.registry.canister_id(),
                self.controller,
                "add_series",
                encode_one(series_params).unwrap(),
            )
            .expect("Registry add_series call failed");

        let add_series_res: AddSeriesResult =
            decode_one(&res_bytes).unwrap_or_else(|_| panic!("Failed to decode add_series result"));
        let series_id = match add_series_res {
            AddSeriesResult::Ok(id) => id,
            AddSeriesResult::Err(e) => panic!("Add series failed: {e:?}"),
        };
        self.pic.tick();
        series_id
    }

    fn add_linear_series(
        &self,
        underlying: &str,
        settlement_cap_value: u128,
        balance_domain: BalanceDomain,
    ) -> SeriesId {
        let series_params = AddSeriesParams {
            resolution: Resolution::new("Settles to oracle spot at expiry"),
            underlying: underlying.to_owned(),
            balance_domain,
            expiry_ns: 2_000_000_000_000_000_000,
            start_ns: None,
            payoff_type: PayoffType::Linear,
            strike: None,
            settlement_cap: Some(Price::new(settlement_cap_value, 6)),
            price_precision: 6,
            payout_unit: PayoutUnit::usd(),
            oracle_source: "Chainlink".to_owned(),
            title: format!("{underlying} Forward"),
            description: Description::plain("Test"),
            outcomes: None,
            icon_url: None,
            banner_url: None,
            trading_access: vec![],
            engine_id: None,
            locale: None,
        };

        register_series(self, series_params)
    }

    fn add_categorical_series(&self, underlying: &str, outcomes: &[&str]) -> SeriesId {
        register_series(
            self,
            AddSeriesParams {
                resolution: Resolution::new("Resolved per oracle at expiry"),
                underlying: underlying.to_owned(),
                balance_domain: BalanceDomain::Settlement,
                expiry_ns: DEFAULT_TEST_EXPIRY_NS,
                start_ns: None,
                payoff_type: PayoffType::Categorical,
                strike: None,
                settlement_cap: None,
                price_precision: 6,
                payout_unit: PayoutUnit::usd(),
                oracle_source: "Chainlink".to_owned(),
                title: format!("{underlying} Categorical"),
                description: Description::plain("Test"),
                outcomes: Some(
                    outcomes
                        .iter()
                        .map(|name| Outcome {
                            id: OutcomeId::from((*name).to_owned()),
                            title: (*name).to_owned(),
                            description: None,
                            icon_url: None,
                        })
                        .collect(),
                ),
                icon_url: None,
                banner_url: None,
                trading_access: vec![],
                engine_id: None,
                locale: None,
            },
        )
    }

    fn add_option_series(
        &self,
        payoff_type: PayoffType,
        underlying: &str,
        strike_value: u128,
    ) -> SeriesId {
        register_series(
            self,
            AddSeriesParams {
                resolution: Resolution::new("Settles to oracle spot at expiry"),
                underlying: underlying.to_owned(),
                balance_domain: BalanceDomain::Settlement,
                expiry_ns: DEFAULT_TEST_EXPIRY_NS,
                start_ns: None,
                title: format!("{underlying} {payoff_type:?}"),
                payoff_type,
                strike: Some(Price::new(strike_value, 6)),
                settlement_cap: None,
                price_precision: 6,
                payout_unit: PayoutUnit::usd(),
                oracle_source: "Chainlink".to_owned(),
                description: Description::plain("Test"),
                outcomes: None,
                icon_url: None,
                banner_url: None,
                trading_access: vec![],
                engine_id: None,
                locale: None,
            },
        )
    }

    fn setup_icrc_asset(&self, args: SetupIcrcAsset<'_>) {
        let SetupIcrcAsset {
            asset_id,
            ledger_id,
            price_usd_value,
            price_decimals,
            haircut_bps,
            latest_transfer_fee,
            allowed_balance_domains,
        } = args;

        let res: RegisterIcrcAssetResult = self
            .clearing
            .update(
                self.controller,
                "register_icrc_asset",
                (RegisterIcrcAssetParams {
                    asset_id: asset_id.to_owned(),
                    ledger_id,
                    haircut_bps,
                    oracle_id: None,
                    is_enabled: true,
                    allowed_balance_domains,
                },),
            )
            .unwrap();

        match res {
            RegisterIcrcAssetResult::Ok => {}
            RegisterIcrcAssetResult::Err(e) => panic!("ICRC asset registration error: {e:?}"),
        }

        self.pic.tick();

        self.clearing
            .update::<(), _>(
                self.controller,
                "update_asset_metrics",
                (UpdateAssetMetricsParams {
                    asset_id: asset_id.to_owned(),
                    metrics: AssetMetrics {
                        price_usd: DecimalValue::new(price_usd_value, price_decimals),
                        latest_transfer_fee,
                        haircut_bps,
                        insurance_fee_ratio: None,
                        protocol_fee_ratio: None,
                        last_updated_ns: None,
                    },
                },),
            )
            .unwrap();

        self.pic.tick();
    }

    fn setup_evm_asset(
        &self,
        asset_id: &str,
        symbol: &str,
        decimals: u8,
        price_usd_value: u128,
        price_decimals: u8,
        haircut_bps: u16,
    ) {
        let params = UpdateCollateralAssetParams {
            config: CollateralAssetConfig {
                asset_id: asset_id.to_owned(),
                asset: Asset::NativeEvm(NativeEvmAsset {
                    chain_id: 1,
                    decimals,
                }),
                symbol: symbol.to_owned(),
                decimals,
                is_enabled: true,
                oracle_id: None,
                allowed_balance_domains: vec![BalanceDomain::Settlement, BalanceDomain::Playground],
            },
        };

        self.clearing
            .update::<(), _>(self.controller, "update_collateral_asset", (params,))
            .unwrap();

        let metrics_params = UpdateAssetMetricsParams {
            asset_id: asset_id.to_owned(),
            metrics: AssetMetrics {
                price_usd: DecimalValue::new(price_usd_value, price_decimals),
                latest_transfer_fee: None,
                haircut_bps,
                insurance_fee_ratio: None,
                protocol_fee_ratio: None,
                last_updated_ns: None,
            },
        };

        self.clearing
            .update::<(), _>(self.controller, "update_asset_metrics", (metrics_params,))
            .unwrap();

        self.pic.tick();
    }

    fn submit_limit_order(
        &self,
        user: Principal,
        order_id: &str,
        series_id: SeriesId,
        side: Side,
        qty: i128,
        price_value: u128,
    ) -> SubmitMatchedTradeResult {
        self.clearing
            .update(
                user,
                "submit_limit_order",
                (SubmitLimitOrderParams {
                    order_id: OrderId::from(order_id.to_owned()),
                    series_id,
                    outcome_id: None,
                    side,
                    qty,
                    price: Price::new(price_value, 6),
                },),
            )
            .unwrap()
    }

    fn register_engine(&self, name: &str, allowed_roles: Vec<EngineRole>) -> EngineId {
        let res: RegisterEngineResult = self
            .registry
            .update(
                self.controller,
                "register_engine",
                (RegisterEngineParams {
                    name: name.to_owned(),
                    description: None,
                    icon_url: None,
                    admins: vec![self.controller],
                    allowed_roles,
                },),
            )
            .unwrap();

        match res {
            RegisterEngineResult::Ok(id) => id,
            RegisterEngineResult::Err(e) => panic!("register_engine failed: {e:?}"),
        }
    }

    fn grant_engine_role(&self, engine_id: &EngineId, grantee: Principal, role: EngineRole) {
        let res: EngineResult = self
            .registry
            .update(
                self.controller,
                "grant_engine_role",
                (GrantEngineRoleParams {
                    engine_id: engine_id.clone(),
                    grantee,
                    role,
                },),
            )
            .unwrap();

        match res {
            EngineResult::Ok => {}
            EngineResult::Err(e) => {
                panic!("grant_engine_role failed: {e:?}")
            }
        }
    }

    fn fork_binary_series(
        &self,
        caller: Principal,
        source_id: &SeriesId,
        trading_access: Vec<TradingAccess>,
        engine_id: Option<EngineId>,
    ) -> AddSeriesResult {
        let fork_params = ForkSeriesParams {
            resolution: None,
            source_series_id: source_id.clone(),
            title: None,
            description: None,
            trading_access,
            engine_id,
            locale: None,
        };

        let res_bytes = self
            .pic
            .update_call(
                self.registry.canister_id(),
                caller,
                "fork_series",
                encode_one(fork_params).unwrap(),
            )
            .expect("Registry fork_series call failed");

        decode_one(&res_bytes).unwrap_or_else(|_| panic!("Failed to decode fork_series result"))
    }
}

/// Registers a series in the registry as the controller and returns its id.
fn register_series(env: &TestSetup, params: AddSeriesParams) -> SeriesId {
    let res_bytes = env
        .pic
        .update_call(
            env.registry.canister_id(),
            env.controller,
            "add_series",
            encode_one(params).unwrap(),
        )
        .expect("Registry add_series call failed");

    let add_series_res: AddSeriesResult =
        decode_one(&res_bytes).unwrap_or_else(|_| panic!("Failed to decode add_series result"));
    let series_id = match add_series_res {
        AddSeriesResult::Ok(id) => id,
        AddSeriesResult::Err(e) => panic!("Add series failed: {e:?}"),
    };
    env.pic.tick();
    series_id
}
