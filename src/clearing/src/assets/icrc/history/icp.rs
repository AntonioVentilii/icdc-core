//! The reader for the ICP ledger: its block log through `query_blocks`, with
//! the archives it points at.
//!
//! The ICP ledger keeps accounts as account identifiers (a hash of the owner
//! and the subaccount), so a transfer is matched by the identifiers of the
//! two ICRC accounts.

use std::collections::BTreeMap;

use candid::{define_function, CandidType, Principal, Reserved};
use ic_cdk::call::Call;
use icrc_ledger_types::icrc1::account::Account;
use serde::Deserialize;
use serde_bytes::ByteBuf;
use sha2::{Digest as _, Sha224};
use shared::types::asset::errors::AssetError;

use super::{malformed, Page, TransferIdentity, HISTORY_PAGE_BLOCKS};
use crate::assets::icrc::handler::{map_ledger_call_failed, LEDGER_CALL_CODE_CANDID_DECODE};

pub(super) const QUERY_BLOCKS: &str = "query_blocks";

/// What the ICP ledger hashes before the owner and the subaccount of an
/// account identifier.
const ACCOUNT_IDENTIFIER_DOMAIN: &[u8] = b"\x0Aaccount-id";

/// Length of the hash of an account identifier.
const ACCOUNT_HASH_BYTES: usize = 28;

/// Length of an account identifier as the ledger writes it: a checksum, then
/// the hash.
const ACCOUNT_IDENTIFIER_BYTES: usize = 32;

/// The range of blocks a request asks for.
#[derive(CandidType, Deserialize, Clone, Debug)]
pub(super) struct BlocksArgs {
    pub start: u64,
    pub length: u64,
}

#[derive(CandidType, Deserialize, Clone, Debug)]
struct Tokens {
    e8s: u64,
}

#[derive(CandidType, Deserialize, Clone, Debug)]
struct TimeStamp {
    timestamp_nanos: u64,
}

/// The one operation the search looks for. The ledger's other operations
/// (mint, burn, approve) are not listed, so a block that holds one decodes
/// with no operation.
#[derive(CandidType, Deserialize, Clone, Debug)]
enum Operation {
    Transfer {
        from: ByteBuf,
        to: ByteBuf,
        amount: Tokens,
        spender: Option<ByteBuf>,
    },
}

#[derive(CandidType, Deserialize, Clone, Debug)]
struct Transaction {
    icrc1_memo: Option<ByteBuf>,
    operation: Option<Operation>,
    created_at_time: TimeStamp,
}

#[derive(CandidType, Deserialize, Clone, Debug)]
struct Block {
    transaction: Transaction,
}

#[derive(CandidType, Deserialize, Clone, Debug)]
struct BlockRange {
    blocks: Vec<Block>,
}

/// What an archive answers: its blocks, or a refusal of the range.
#[derive(CandidType, Deserialize, Clone, Debug)]
enum ArchiveResult {
    Ok(BlockRange),
    Err(Reserved),
}

define_function!(ArchiveFn : (BlocksArgs) -> (ArchiveResult) query);

#[derive(CandidType, Deserialize, Clone, Debug)]
struct ArchivedRange {
    start: u64,
    length: u64,
    callback: ArchiveFn,
}

#[derive(CandidType, Deserialize, Clone, Debug)]
pub(super) struct QueryBlocksResponse {
    chain_length: u64,
    blocks: Vec<Block>,
    first_block_index: u64,
    archived_blocks: Vec<ArchivedRange>,
}

/// The hash of the ICP ledger's account identifier of `account`: SHA-224 of
/// the domain, the owner and the subaccount (all zeros when there is none).
fn account_hash(account: &Account) -> [u8; ACCOUNT_HASH_BYTES] {
    let mut hasher = Sha224::new();
    hasher.update(ACCOUNT_IDENTIFIER_DOMAIN);
    hasher.update(account.owner.as_slice());
    hasher.update(account.effective_subaccount());
    hasher.finalize().into()
}

/// Whether `identifier`, as a block holds it, is the account identifier of
/// `account`. A block writes the checksum before the hash; the hash alone is
/// accepted too.
fn is_account(identifier: &[u8], account: &Account) -> bool {
    let hash = match identifier.len() {
        ACCOUNT_IDENTIFIER_BYTES => &identifier[ACCOUNT_IDENTIFIER_BYTES - ACCOUNT_HASH_BYTES..],
        ACCOUNT_HASH_BYTES => identifier,
        _ => return false,
    };
    hash == account_hash(account)
}

/// Whether `block` records the transfer `identity` describes.
fn block_matches(block: &Block, identity: &TransferIdentity) -> bool {
    let transaction = &block.transaction;
    let Some(Operation::Transfer {
        from,
        to,
        amount,
        spender,
    }) = &transaction.operation
    else {
        return false;
    };
    // A spender is written only for a `transfer_from`.
    let same_spender = match (spender, &identity.spender) {
        (None, None) => true,
        (Some(written), Some(expected)) => is_account(written, expected),
        _ => false,
    };

    transaction.created_at_time.timestamp_nanos == identity.created_at_time_ns
        && transaction.icrc1_memo.as_ref().map(|memo| memo.as_slice()) == identity.memo.as_deref()
        && u128::from(amount.e8s) == identity.amount
        && same_spender
        && is_account(from, &identity.from)
        && is_account(to, &identity.to)
}

fn index_blocks(page: &mut Page, identity: &TransferIdentity, first: u64, blocks: &[Block]) {
    for (index, block) in (first..).zip(blocks) {
        page.matches.insert(index, block_matches(block, identity));
    }
}

fn decode_failed(method: &str, message: String) -> AssetError {
    AssetError::CallError {
        method: method.to_owned(),
        code: LEDGER_CALL_CODE_CANDID_DECODE,
        message,
    }
}

/// Asks `ledger` for the blocks from `start` on, at most `length` of them.
pub(super) async fn query_blocks(
    ledger: Principal,
    start: u64,
    length: u64,
) -> Result<QueryBlocksResponse, AssetError> {
    let response = Call::bounded_wait(ledger, QUERY_BLOCKS)
        .with_args(&(BlocksArgs { start, length },))
        .await
        .map_err(|e| map_ledger_call_failed(QUERY_BLOCKS, e))?;

    let (answer,) = response
        .candid_tuple::<(QueryBlocksResponse,)>()
        .map_err(|e| decode_failed(QUERY_BLOCKS, e.to_string()))?;
    Ok(answer)
}

async fn archived_blocks(range: &ArchivedRange) -> Result<Vec<Block>, AssetError> {
    let method = range.callback.0.method.as_str();
    let response = Call::bounded_wait(range.callback.0.principal, method)
        .with_args(&(BlocksArgs {
            start: range.start,
            length: range.length,
        },))
        .await
        .map_err(|e| map_ledger_call_failed(method, e))?;

    let (answer,) = response
        .candid_tuple::<(ArchiveResult,)>()
        .map_err(|e| decode_failed(method, e.to_string()))?;
    match answer {
        ArchiveResult::Ok(range) => Ok(range.blocks),
        ArchiveResult::Err(_) => Err(malformed(method, "the archive refused the range")),
    }
}

/// Reads the blocks of `ledger` from `start` on, archived ones included, and
/// says for each whether it records the transfer `identity` describes.
pub(super) async fn read_page(
    ledger: Principal,
    identity: &TransferIdentity,
    start: u64,
) -> Result<Page, AssetError> {
    let answer = query_blocks(ledger, start, HISTORY_PAGE_BLOCKS).await?;

    let mut page = Page {
        log_length: answer.chain_length,
        matches: BTreeMap::new(),
    };
    index_blocks(
        &mut page,
        identity,
        answer.first_block_index,
        &answer.blocks,
    );
    for range in &answer.archived_blocks {
        let blocks = archived_blocks(range).await?;
        index_blocks(&mut page, identity, range.start, &blocks);
    }
    Ok(page)
}

#[cfg(test)]
mod tests {
    use candid::{decode_one, encode_one, CandidType, Principal};
    use hex::{decode, encode};
    use icrc_ledger_types::icrc1::account::Account;
    use serde_bytes::ByteBuf;

    use super::{
        account_hash, block_matches, index_blocks, is_account, Block, Operation, TimeStamp, Tokens,
        Transaction,
    };
    use crate::assets::icrc::history::{Page, TransferIdentity};

    const CREATED: u64 = 1_700_000_000_000_000_000;

    /// Makes an identity differ in one field; the account is one that is in
    /// neither side of the transfer.
    type Change = fn(&mut TransferIdentity, Account);

    fn identity() -> TransferIdentity {
        TransferIdentity {
            from: Account {
                owner: Principal::from_slice(&[1, 1, 1]),
                subaccount: Some([7; 32]),
            },
            to: Account {
                owner: Principal::from_slice(&[2, 1, 1]),
                subaccount: None,
            },
            spender: None,
            amount: 500,
            memo: Some(vec![9; 32]),
            created_at_time_ns: CREATED,
        }
    }

    /// An account identifier as a block holds it: four checksum bytes, which
    /// the search does not read, then the hash.
    fn identifier(account: &Account) -> ByteBuf {
        let mut bytes = vec![0xAA; 4];
        bytes.extend_from_slice(&account_hash(account));
        ByteBuf::from(bytes)
    }

    /// The block the ICP ledger writes for the transfer `identity` describes.
    fn block_of(identity: &TransferIdentity) -> Block {
        Block {
            transaction: Transaction {
                icrc1_memo: identity.memo.clone().map(ByteBuf::from),
                operation: Some(Operation::Transfer {
                    from: identifier(&identity.from),
                    to: identifier(&identity.to),
                    amount: Tokens {
                        e8s: u64::try_from(identity.amount).unwrap(),
                    },
                    spender: identity.spender.as_ref().map(identifier),
                }),
                created_at_time: TimeStamp {
                    timestamp_nanos: identity.created_at_time_ns,
                },
            },
        }
    }

    /// The identifier of a known account, as `dfx ledger account-id` prints
    /// it for the anonymous principal: the hash follows the four checksum
    /// bytes.
    #[test]
    fn the_account_hash_is_the_ledgers() {
        let anonymous = Account {
            owner: Principal::anonymous(),
            subaccount: None,
        };
        let expected = "1c7a48ba6a562aa9eaa2481a9049cdf0433b9738c992d698c31d8abf89cadc79";

        assert_eq!(encode(account_hash(&anonymous)), expected[8..]);
        assert!(is_account(&decode(expected).unwrap(), &anonymous));
        assert!(is_account(&decode(&expected[8..]).unwrap(), &anonymous));
        assert!(!is_account(&decode(&expected[10..]).unwrap(), &anonymous));
    }

    #[test]
    fn a_default_subaccount_is_the_same_account_written_out_or_left_out() {
        let owner = Principal::from_slice(&[5, 1, 1]);
        let left_out = Account {
            owner,
            subaccount: None,
        };
        let written_out = Account {
            owner,
            subaccount: Some([0; 32]),
        };
        let other = Account {
            owner,
            subaccount: Some([1; 32]),
        };

        assert_eq!(account_hash(&left_out), account_hash(&written_out));
        assert_ne!(account_hash(&left_out), account_hash(&other));
    }

    #[test]
    fn the_block_of_the_transfer_matches() {
        let identity = identity();
        assert!(block_matches(&block_of(&identity), &identity));
    }

    #[test]
    fn a_transfer_from_matches_only_with_its_spender() {
        let plain = identity();
        let mut pulled = plain.clone();
        pulled.spender = Some(Account {
            owner: Principal::from_slice(&[3, 1, 1]),
            subaccount: None,
        });
        let mut by_another = pulled.clone();
        by_another.spender = Some(Account {
            owner: Principal::from_slice(&[4, 1, 1]),
            subaccount: None,
        });

        assert!(block_matches(&block_of(&pulled), &pulled));
        assert!(!block_matches(&block_of(&by_another), &pulled));
        assert!(!block_matches(&block_of(&plain), &pulled));
        assert!(!block_matches(&block_of(&pulled), &plain));
    }

    #[test]
    fn any_other_field_makes_it_another_transfer() {
        let identity = identity();
        let stranger = Account {
            owner: Principal::from_slice(&[9, 1, 1]),
            subaccount: None,
        };
        let changes: Vec<(&str, Change)> = vec![
            ("amount", |other, _| other.amount = 501),
            ("created_at_time", |other, _| other.created_at_time_ns += 1),
            ("memo", |other, _| other.memo = Some(vec![8; 32])),
            ("no memo", |other, _| other.memo = None),
            ("from", |other, stranger| other.from = stranger),
            ("to", |other, stranger| other.to = stranger),
        ];
        for (field, change) in changes {
            let mut other = identity.clone();
            change(&mut other, stranger);
            assert!(
                !block_matches(&block_of(&other), &identity),
                "changed {field}"
            );
        }
    }

    #[test]
    fn a_transfer_sent_without_a_memo_matches_only_a_block_without_one() {
        let mut identity = identity();
        let with_memo = block_of(&identity);
        identity.memo = None;

        assert!(!block_matches(&with_memo, &identity));
        assert!(block_matches(&block_of(&identity), &identity));
    }

    /// The ledger's own shape of a block, with the operations and the fields
    /// the search does not read.
    #[derive(CandidType)]
    struct LedgerTokens {
        e8s: u64,
    }

    #[derive(CandidType)]
    enum LedgerOperation {
        Mint {
            to: ByteBuf,
            amount: LedgerTokens,
        },
        Transfer {
            from: ByteBuf,
            to: ByteBuf,
            amount: LedgerTokens,
            fee: LedgerTokens,
            spender: Option<ByteBuf>,
        },
    }

    #[derive(CandidType)]
    struct LedgerTimeStamp {
        timestamp_nanos: u64,
    }

    #[derive(CandidType)]
    struct LedgerTransaction {
        memo: u64,
        icrc1_memo: Option<ByteBuf>,
        operation: Option<LedgerOperation>,
        created_at_time: LedgerTimeStamp,
    }

    #[derive(CandidType)]
    struct LedgerBlock {
        parent_hash: Option<ByteBuf>,
        transaction: LedgerTransaction,
        timestamp: LedgerTimeStamp,
    }

    fn ledger_block(operation: LedgerOperation, identity: &TransferIdentity) -> LedgerBlock {
        LedgerBlock {
            parent_hash: Some(ByteBuf::from(vec![3; 32])),
            transaction: LedgerTransaction {
                memo: 0,
                icrc1_memo: identity.memo.clone().map(ByteBuf::from),
                operation: Some(operation),
                created_at_time: LedgerTimeStamp {
                    timestamp_nanos: identity.created_at_time_ns,
                },
            },
            timestamp: LedgerTimeStamp {
                timestamp_nanos: identity.created_at_time_ns + 5,
            },
        }
    }

    #[test]
    fn a_block_as_the_ledger_encodes_it_decodes_and_matches() {
        let identity = identity();
        let transfer = ledger_block(
            LedgerOperation::Transfer {
                from: identifier(&identity.from),
                to: identifier(&identity.to),
                amount: LedgerTokens { e8s: 500 },
                fee: LedgerTokens { e8s: 10_000 },
                spender: None,
            },
            &identity,
        );

        let block: Block = decode_one(&encode_one(transfer).unwrap()).unwrap();

        assert!(block_matches(&block, &identity));
    }

    #[test]
    fn a_block_of_another_operation_decodes_and_does_not_match() {
        let identity = identity();
        let mint = ledger_block(
            LedgerOperation::Mint {
                to: identifier(&identity.to),
                amount: LedgerTokens { e8s: 500 },
            },
            &identity,
        );

        let block: Block = decode_one(&encode_one(mint).unwrap()).unwrap();

        assert!(block.transaction.operation.is_none());
        assert!(!block_matches(&block, &identity));
    }

    #[test]
    fn blocks_are_indexed_from_the_first_of_their_range() {
        let identity = identity();
        let mut other = identity.clone();
        other.amount = 1;
        let mut page = Page::default();

        index_blocks(
            &mut page,
            &identity,
            40,
            &[block_of(&other), block_of(&identity)],
        );

        let indexed: Vec<(u64, bool)> = page.matches.into_iter().collect();
        assert_eq!(indexed, vec![(40, false), (41, true)]);
    }
}
