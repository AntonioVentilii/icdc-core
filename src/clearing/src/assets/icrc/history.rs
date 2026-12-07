//! Reads an ICRC ledger's block log (ICRC-3 `icrc3_get_blocks`) to find one
//! transfer in it.
//!
//! A transfer whose answer was lost is neither assumed done nor assumed
//! failed: the ledger's history says which. The search follows the ledger's
//! archives, runs in bounded passes and reports how far it got, so a plan can
//! continue it later from the same block.

use std::collections::BTreeMap;

use candid::{Nat, Principal};
use ic_cdk::call::Call;
use icrc_ledger_types::{
    icrc::generic_value::ICRC3Value,
    icrc1::account::Account,
    icrc3::blocks::{BlockWithId, GetBlocksRequest, GetBlocksResult},
};
use num_traits::ToPrimitive as _;
use shared::types::asset::errors::AssetError;

use super::handler::{
    map_ledger_call_failed, LEDGER_CALL_CODE_CANDID_DECODE, LEDGER_CALL_CODE_MALFORMED_HISTORY,
};

const ICRC3_GET_BLOCKS: &str = "icrc3_get_blocks";

/// Blocks asked for in one request. A ledger answers with fewer when its own
/// limit is lower.
const HISTORY_PAGE_BLOCKS: u64 = 2_000;

/// Requests to the ledger one pass may make before it reports how far it got.
/// Requests to archives the ledger points at come on top, so a pass always
/// finishes the page it started.
const MAX_LEDGER_REQUESTS_PER_PASS: u32 = 10;

/// What makes a transfer the one a plan sent: the fields the plan keeps the same on
/// every attempt. The fee is left out on purpose, since the ledger's fee may
/// change between two attempts of the same plan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TransferIdentity {
    /// The account debited.
    pub from: Account,
    /// The account credited.
    pub to: Account,
    /// The amount, in the ledger's base units.
    pub amount: u128,
    /// The memo; `None` matches only a transfer without one.
    pub memo: Option<Vec<u8>>,
    /// The `created_at_time` of the transfer.
    pub created_at_time_ns: u64,
}

/// How far one pass over the ledger's history got.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HistoryScan {
    /// The block that holds the transfer, when the pass found it.
    pub found: Option<u128>,
    /// The first block the pass did not search.
    pub next_block: u64,
    /// The length of the ledger's block log, as the ledger last reported it.
    pub log_length: u64,
}

impl HistoryScan {
    /// Whether the pass searched every block the ledger had.
    #[must_use]
    pub fn reached_tip(&self) -> bool {
        self.next_block >= self.log_length
    }
}

fn malformed(message: &str) -> AssetError {
    AssetError::CallError {
        method: ICRC3_GET_BLOCKS.to_owned(),
        code: LEDGER_CALL_CODE_MALFORMED_HISTORY,
        message: message.to_owned(),
    }
}

fn account_of(value: Option<&ICRC3Value>) -> Option<Account> {
    let ICRC3Value::Array(parts) = value? else {
        return None;
    };
    let ICRC3Value::Blob(owner) = parts.first()? else {
        return None;
    };
    let subaccount = match parts.get(1) {
        None => None,
        Some(ICRC3Value::Blob(bytes)) => Some(<[u8; 32]>::try_from(bytes.as_slice()).ok()?),
        Some(_) => return None,
    };
    Some(Account {
        owner: Principal::try_from_slice(owner).ok()?,
        subaccount,
    })
}

fn nat_of(value: Option<&ICRC3Value>) -> Option<&Nat> {
    match value? {
        ICRC3Value::Nat(nat) => Some(nat),
        _ => None,
    }
}

/// Whether `tx` of a block of type `block_type` is a transfer between two
/// accounts: an ICRC-1 transfer or an ICRC-2 `transfer_from`. A ledger names
/// the kind in the block type, or, in blocks written before block types
/// existed, in the transaction's `op`.
fn is_transfer(block_type: Option<&ICRC3Value>, tx: &BTreeMap<String, ICRC3Value>) -> bool {
    match (block_type, tx.get("op")) {
        (Some(ICRC3Value::Text(kind)), _) => kind == "1xfer" || kind == "2xfer",
        (None, Some(ICRC3Value::Text(op))) => op == "xfer",
        _ => false,
    }
}

/// Whether `block` records the transfer `identity` describes.
#[must_use]
pub fn block_matches(block: &ICRC3Value, identity: &TransferIdentity) -> bool {
    let ICRC3Value::Map(block) = block else {
        return false;
    };
    let Some(ICRC3Value::Map(tx)) = block.get("tx") else {
        return false;
    };
    let memo = match tx.get("memo") {
        None => None,
        Some(ICRC3Value::Blob(bytes)) => Some(bytes.as_slice()),
        Some(_) => return false,
    };

    is_transfer(block.get("btype"), tx)
        && memo == identity.memo.as_deref()
        && nat_of(tx.get("ts")) == Some(&Nat::from(identity.created_at_time_ns))
        && nat_of(tx.get("amt")) == Some(&Nat::from(identity.amount))
        && account_of(tx.get("from")) == Some(identity.from)
        && account_of(tx.get("to")) == Some(identity.to)
}

/// Searches `blocks` in order from `next_block` and stops at the first gap:
/// a block that was not returned has not been searched. Returns the block
/// holding the transfer, if one does, and the first block not searched.
fn search_page(
    identity: &TransferIdentity,
    mut next_block: u64,
    blocks: &BTreeMap<u64, ICRC3Value>,
) -> (Option<u64>, u64) {
    while let Some(block) = blocks.get(&next_block) {
        if block_matches(block, identity) {
            return (Some(next_block), next_block);
        }
        next_block = next_block.saturating_add(1);
    }
    (None, next_block)
}

/// Refuses a log that ends before `next_block`. Every block below
/// `next_block` was seen in this ledger's log, so a shorter log is not the
/// same log (a ledger installed anew under the same principal, say), and
/// finding nothing in it would prove nothing.
fn ensure_log_reaches(next_block: u64, log_length: u64) -> Result<(), AssetError> {
    if log_length < next_block {
        return Err(malformed(
            "the ledger's log is shorter than a block it returned earlier",
        ));
    }
    Ok(())
}

fn index_blocks(
    into: &mut BTreeMap<u64, ICRC3Value>,
    blocks: Vec<BlockWithId>,
) -> Result<(), AssetError> {
    for BlockWithId { id, block } in blocks {
        let id =
            id.0.to_u64()
                .ok_or_else(|| malformed("block index above u64"))?;
        into.insert(id, block);
    }
    Ok(())
}

async fn get_blocks(
    canister: Principal,
    method: &str,
    requests: &[GetBlocksRequest],
) -> Result<GetBlocksResult, AssetError> {
    let response = Call::bounded_wait(canister, method)
        .with_args(&(requests,))
        .await
        .map_err(|e| map_ledger_call_failed(method, e))?;

    let (result,) =
        response
            .candid_tuple::<(GetBlocksResult,)>()
            .map_err(|e| AssetError::CallError {
                method: method.to_owned(),
                code: LEDGER_CALL_CODE_CANDID_DECODE,
                message: e.to_string(),
            })?;
    Ok(result)
}

/// Searches the history of `ledger` for the transfer `identity` describes,
/// from block `from_block` on.
///
/// The pass ends when it finds the transfer, when it has searched every block
/// the ledger has, or when it has used its requests; [`HistoryScan`] says
/// which, and where a later pass continues. A ledger that does not offer
/// `icrc3_get_blocks` fails the call, and the error names the method.
pub async fn find_transfer(
    ledger: Principal,
    identity: &TransferIdentity,
    from_block: u64,
) -> Result<HistoryScan, AssetError> {
    let mut next_block = from_block;
    let mut requests_made = 0_u32;

    loop {
        let request = [GetBlocksRequest {
            start: Nat::from(next_block),
            length: Nat::from(HISTORY_PAGE_BLOCKS),
        }];
        let page = get_blocks(ledger, ICRC3_GET_BLOCKS, &request).await?;
        requests_made = requests_made.saturating_add(1);

        let log_length = page
            .log_length
            .0
            .to_u64()
            .ok_or_else(|| malformed("log length above u64"))?;

        ensure_log_reaches(next_block, log_length)?;

        let mut blocks = BTreeMap::new();
        index_blocks(&mut blocks, page.blocks)?;
        for archived in page.archived_blocks {
            let part = get_blocks(
                archived.callback.canister_id,
                &archived.callback.method,
                &archived.args,
            )
            .await?;
            index_blocks(&mut blocks, part.blocks)?;
        }

        let (found, searched_to) = search_page(identity, next_block, &blocks);
        let scan = HistoryScan {
            found: found.map(u128::from),
            next_block: searched_to,
            log_length,
        };
        if scan.found.is_some() || scan.reached_tip() {
            return Ok(scan);
        }
        if searched_to == next_block {
            return Err(malformed(
                "the ledger returned none of the blocks asked for",
            ));
        }
        if requests_made >= MAX_LEDGER_REQUESTS_PER_PASS {
            return Ok(scan);
        }
        next_block = searched_to;
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use candid::{Nat, Principal};
    use icrc_ledger_types::{icrc::generic_value::ICRC3Value, icrc1::account::Account};
    use serde_bytes::ByteBuf;

    use super::{block_matches, ensure_log_reaches, search_page, HistoryScan, TransferIdentity};

    const CREATED: u64 = 1_700_000_000_000_000_000;

    fn owner(byte: u8) -> Principal {
        Principal::from_slice(&[byte, 1, 1])
    }

    fn identity() -> TransferIdentity {
        TransferIdentity {
            from: Account {
                owner: owner(1),
                subaccount: Some([7; 32]),
            },
            to: Account {
                owner: owner(2),
                subaccount: None,
            },
            amount: 500,
            memo: Some(vec![9; 32]),
            created_at_time_ns: CREATED,
        }
    }

    fn account(account: &Account) -> ICRC3Value {
        let mut parts = vec![ICRC3Value::Blob(ByteBuf::from(
            account.owner.as_slice().to_vec(),
        ))];
        if let Some(subaccount) = account.subaccount {
            parts.push(ICRC3Value::Blob(ByteBuf::from(subaccount.to_vec())));
        }
        ICRC3Value::Array(parts)
    }

    /// The block an ICRC ledger writes for the transfer `identity` describes.
    fn block_of(identity: &TransferIdentity) -> BTreeMap<String, ICRC3Value> {
        let mut tx = BTreeMap::new();
        tx.insert("op".to_owned(), ICRC3Value::Text("xfer".to_owned()));
        tx.insert("from".to_owned(), account(&identity.from));
        tx.insert("to".to_owned(), account(&identity.to));
        tx.insert(
            "amt".to_owned(),
            ICRC3Value::Nat(Nat::from(identity.amount)),
        );
        tx.insert(
            "ts".to_owned(),
            ICRC3Value::Nat(Nat::from(identity.created_at_time_ns)),
        );
        if let Some(memo) = &identity.memo {
            tx.insert(
                "memo".to_owned(),
                ICRC3Value::Blob(ByteBuf::from(memo.clone())),
            );
        }
        let mut block = BTreeMap::new();
        block.insert("ts".to_owned(), ICRC3Value::Nat(Nat::from(CREATED + 5)));
        block.insert("fee".to_owned(), ICRC3Value::Nat(Nat::from(10_000_u64)));
        block.insert("tx".to_owned(), ICRC3Value::Map(tx));
        block
    }

    fn with_tx(
        mut block: BTreeMap<String, ICRC3Value>,
        change: impl FnOnce(&mut BTreeMap<String, ICRC3Value>),
    ) -> ICRC3Value {
        if let Some(ICRC3Value::Map(tx)) = block.get_mut("tx") {
            change(tx);
        }
        ICRC3Value::Map(block)
    }

    #[test]
    fn the_block_of_the_transfer_matches() {
        let identity = identity();
        assert!(block_matches(
            &ICRC3Value::Map(block_of(&identity)),
            &identity
        ));

        // A `transfer_from` is recorded with a spender and its own block type.
        let mut by_spender = block_of(&identity);
        by_spender.insert("btype".to_owned(), ICRC3Value::Text("2xfer".to_owned()));
        let by_spender = with_tx(by_spender, |tx| {
            tx.insert(
                "spender".to_owned(),
                account(&Account {
                    owner: owner(3),
                    subaccount: None,
                }),
            );
        });
        assert!(block_matches(&by_spender, &identity));
    }

    #[test]
    fn the_fee_is_not_part_of_the_identity() {
        let identity = identity();
        let block = with_tx(block_of(&identity), |tx| {
            tx.insert("fee".to_owned(), ICRC3Value::Nat(Nat::from(25_u64)));
        });
        assert!(block_matches(&block, &identity));
    }

    #[test]
    fn a_default_subaccount_matches_written_out_or_left_out() {
        let mut identity = identity();
        identity.to.subaccount = Some([0; 32]);
        let mut left_out = identity.clone();
        left_out.to.subaccount = None;

        assert!(block_matches(
            &ICRC3Value::Map(block_of(&left_out)),
            &identity
        ));
        assert!(block_matches(
            &ICRC3Value::Map(block_of(&identity)),
            &left_out
        ));
    }

    #[test]
    fn any_other_field_makes_it_another_transfer() {
        let identity = identity();
        let nat = |n: u128| ICRC3Value::Nat(Nat::from(n));
        let other_account = account(&Account {
            owner: owner(9),
            subaccount: None,
        });
        let changes: Vec<(&str, Option<ICRC3Value>)> = vec![
            ("amt", Some(nat(501))),
            ("ts", Some(nat(u128::from(CREATED) + 1))),
            ("ts", None),
            ("memo", Some(ICRC3Value::Blob(ByteBuf::from(vec![8; 32])))),
            ("memo", None),
            ("from", Some(other_account.clone())),
            ("to", Some(other_account)),
            ("op", Some(ICRC3Value::Text("mint".to_owned()))),
        ];
        for (field, value) in changes {
            let block = with_tx(block_of(&identity), |tx| match value {
                Some(value) => {
                    tx.insert(field.to_owned(), value);
                }
                None => {
                    tx.remove(field);
                }
            });
            assert!(!block_matches(&block, &identity), "changed {field}");
        }

        // The block type decides when it is there.
        let mut approval = block_of(&identity);
        approval.insert("btype".to_owned(), ICRC3Value::Text("2approve".to_owned()));
        assert!(!block_matches(&ICRC3Value::Map(approval), &identity));
    }

    #[test]
    fn a_transfer_sent_without_a_memo_matches_only_a_block_without_one() {
        let mut identity = identity();
        let with_memo = ICRC3Value::Map(block_of(&identity));
        identity.memo = None;

        assert!(!block_matches(&with_memo, &identity));
        assert!(block_matches(
            &ICRC3Value::Map(block_of(&identity)),
            &identity
        ));
    }

    #[test]
    fn the_search_stops_at_the_transfer_or_at_the_first_gap() {
        let identity = identity();
        let mut other = identity.clone();
        other.amount = 1;
        let other = ICRC3Value::Map(block_of(&other));

        let mut blocks = BTreeMap::new();
        blocks.insert(10, other.clone());
        blocks.insert(11, other.clone());
        // Block 12 was not returned: 13 has not been searched in order.
        blocks.insert(13, ICRC3Value::Map(block_of(&identity)));
        assert_eq!(search_page(&identity, 10, &blocks), (None, 12));

        blocks.insert(12, other);
        assert_eq!(search_page(&identity, 10, &blocks), (Some(13), 13));
        assert_eq!(search_page(&identity, 14, &blocks), (None, 14));
    }

    #[test]
    fn a_pass_reached_the_tip_when_no_block_is_left() {
        let scan = |next_block| HistoryScan {
            found: None,
            next_block,
            log_length: 20,
        };
        assert!(!scan(19).reached_tip());
        assert!(scan(20).reached_tip());
    }

    #[test]
    fn a_log_shorter_than_a_block_already_seen_is_refused() {
        assert!(ensure_log_reaches(20, 20).is_ok());
        assert!(ensure_log_reaches(20, 25).is_ok());
        assert!(ensure_log_reaches(20, 19).is_err());
    }
}
