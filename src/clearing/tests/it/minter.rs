use core::time::Duration;

use candid::{Nat, Principal};
use icrc_ledger_types::icrc1::account::Account;
use shared::types::minter::{
    Config as MinterConfig, MintParams, MintResult, MINT_REQUEST_RETENTION_NS,
};

use crate::utils::{
    pic_canister::PicCanister,
    test_environment::{deploy_ledger_minted_by, test_user, TestSetup},
    PicCanisterTrait,
};

/// A minter whose ledger mints on its transfers, as in a deployment.
struct Mint {
    env: TestSetup,
    ledger: PicCanister,
    /// When the requests of the test were created.
    created_at_time_ns: u64,
}

impl Mint {
    fn new() -> Self {
        let env = TestSetup::default();
        let ledger = deploy_ledger_minted_by(&env, env.minter.canister_id());
        env.minter
            .update::<(), _>(
                env.controller,
                "update_config",
                (MinterConfig {
                    ledger_canister: ledger.canister_id(),
                    authorized_callers: vec![env.controller],
                },),
            )
            .expect("pointing the minter at the ledger failed");
        let created_at_time_ns = env.pic.get_time().as_nanos_since_unix_epoch();
        Self {
            env,
            ledger,
            created_at_time_ns,
        }
    }

    fn mint(&self, key: &str, to: Principal, amount: u64) -> MintResult {
        self.env
            .minter
            .update(
                self.env.controller,
                "mint",
                (MintParams {
                    to,
                    amount: Nat::from(amount),
                    request_key: key.to_owned(),
                    created_at_time_ns: self.created_at_time_ns,
                },),
            )
            .unwrap()
    }

    fn balance(&self, owner: Principal) -> Nat {
        self.ledger
            .query(
                self.env.controller,
                "icrc1_balance_of",
                (Account {
                    owner,
                    subaccount: None,
                },),
            )
            .expect("icrc1_balance_of failed")
    }
}

/// A call that repeats a request key repeats the same mint: the ledger holds
/// one transfer, and every call answers with its block.
#[test]
fn a_retried_mint_mints_once() {
    let mint = Mint::new();
    let to = test_user(54);

    let MintResult::Ok(block) = mint.mint("payout-1", to, 700) else {
        panic!("the first mint must succeed");
    };
    for _ in 0..2 {
        let again = mint.mint("payout-1", to, 700);
        assert!(
            matches!(&again, MintResult::Ok(b) if *b == block),
            "got {again:?}"
        );
    }
    assert_eq!(mint.balance(to), Nat::from(700_u64));

    // Another key is another mint.
    let MintResult::Ok(other) = mint.mint("payout-2", to, 700) else {
        panic!("a mint under a new key must succeed");
    };
    assert_ne!(other, block);
    assert_eq!(mint.balance(to), Nat::from(1_400_u64));

    // A key names one mint: another amount or recipient under it is refused.
    for (recipient, amount) in [(to, 701), (test_user(55), 700)] {
        let res = mint.mint("payout-1", recipient, amount);
        assert!(matches!(res, MintResult::Err(_)), "got {res:?}");
    }
    assert_eq!(mint.balance(to), Nat::from(1_400_u64));
    assert_eq!(mint.balance(test_user(55)), Nat::from(0_u64));
}

/// The answer to a mint is lost while the ledger executed it. The retry sends
/// the same transfer, the ledger answers that it already holds it, and nothing
/// is minted a second time. An upgrade in between changes nothing: the
/// request is kept across it.
#[test]
fn a_mint_whose_answer_was_lost_is_deduplicated_by_the_ledger() {
    let mint = Mint::new();
    let (env, to) = (&mint.env, test_user(54));
    let minter = env.minter.canister_id();

    // The ledger is away: the first attempt fails in transit.
    env.pic
        .stop_canister(mint.ledger.canister_id(), Some(env.controller))
        .unwrap();
    let res = mint.mint("payout-1", to, 700);
    assert!(matches!(res, MintResult::Err(_)), "got {res:?}");
    env.pic
        .start_canister(mint.ledger.canister_id(), Some(env.controller))
        .unwrap();
    let before_the_answer = env
        .pic
        .take_canister_snapshot(minter, Some(env.controller), None)
        .unwrap();

    // The retry mints...
    let MintResult::Ok(block) = mint.mint("payout-1", to, 700) else {
        panic!("the retry must mint");
    };
    assert_eq!(mint.balance(to), Nat::from(700_u64));
    // ...and the minter never learns it.
    env.pic.stop_canister(minter, Some(env.controller)).unwrap();
    env.pic
        .load_canister_snapshot(minter, Some(env.controller), before_the_answer.id)
        .unwrap();
    env.pic
        .start_canister(minter, Some(env.controller))
        .unwrap();

    let again = mint.mint("payout-1", to, 700);
    assert!(
        matches!(&again, MintResult::Ok(b) if *b == block),
        "got {again:?}"
    );
    assert_eq!(mint.balance(to), Nat::from(700_u64));
}

/// The minter keeps a request for its retention only. Past it, the same
/// request is refused instead of minting again, so dropping its record lets
/// nothing through.
#[test]
fn a_request_older_than_the_retention_mints_nothing_more() {
    let mint = Mint::new();
    let to = test_user(54);
    assert!(matches!(mint.mint("payout-1", to, 700), MintResult::Ok(_)));

    mint.env
        .pic
        .advance_time(Duration::from_nanos(MINT_REQUEST_RETENTION_NS + 1));
    mint.env.pic.tick();

    let res = mint.mint("payout-1", to, 700);
    assert!(matches!(res, MintResult::Err(_)), "got {res:?}");
    assert_eq!(mint.balance(to), Nat::from(700_u64));
}
