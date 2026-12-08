//! The ICRC-3 reader: a ledger's block log through `icrc3_get_blocks`, with
//! the archives it points at.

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

use super::{malformed, Page, TransferIdentity, HISTORY_PAGE_BLOCKS};
use crate::assets::icrc::handler::{map_ledger_call_failed, LEDGER_CALL_CODE_CANDID_DECODE};

pub(super) const ICRC3_GET_BLOCKS: &str = "icrc3_get_blocks";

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
fn block_matches(block: &ICRC3Value, identity: &TransferIdentity) -> bool {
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

    // A spender is written only for a `transfer_from`. `Account` compares
    // the default subaccount equal whether it is written out or left out.
    let spender = match tx.get("spender") {
        None => None,
        Some(value) => match account_of(Some(value)) {
            Some(account) => Some(account),
            None => return false,
        },
    };

    is_transfer(block.get("btype"), tx)
        && spender == identity.spender
        && memo == identity.memo.as_deref()
        && nat_of(tx.get("ts")) == Some(&Nat::from(identity.created_at_time_ns))
        && nat_of(tx.get("amt")) == Some(&Nat::from(identity.amount))
        && account_of(tx.get("from")) == Some(identity.from)
        && account_of(tx.get("to")) == Some(identity.to)
}

fn index_blocks(
    page: &mut Page,
    identity: &TransferIdentity,
    blocks: Vec<BlockWithId>,
) -> Result<(), AssetError> {
    for BlockWithId { id, block } in blocks {
        let id =
            id.0.to_u64()
                .ok_or_else(|| malformed(ICRC3_GET_BLOCKS, "block index above u64"))?;
        page.matches.insert(id, block_matches(&block, identity));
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

/// Reads the blocks of `ledger` from `start` on, archived ones included, and
/// says for each whether it records the transfer `identity` describes.
pub(super) async fn read_page(
    ledger: Principal,
    identity: &TransferIdentity,
    start: u64,
) -> Result<Page, AssetError> {
    let request = [GetBlocksRequest {
        start: Nat::from(start),
        length: Nat::from(HISTORY_PAGE_BLOCKS),
    }];
    let answer = get_blocks(ledger, ICRC3_GET_BLOCKS, &request).await?;

    let mut page = Page {
        log_length: answer
            .log_length
            .0
            .to_u64()
            .ok_or_else(|| malformed(ICRC3_GET_BLOCKS, "log length above u64"))?,
        matches: BTreeMap::new(),
    };
    index_blocks(&mut page, identity, answer.blocks)?;
    for archived in answer.archived_blocks {
        let part = get_blocks(
            archived.callback.canister_id,
            &archived.callback.method,
            &archived.args,
        )
        .await?;
        index_blocks(&mut page, identity, part.blocks)?;
    }
    Ok(page)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use candid::{Nat, Principal};
    use icrc_ledger_types::{icrc::generic_value::ICRC3Value, icrc1::account::Account};
    use serde_bytes::ByteBuf;

    use super::block_matches;
    use crate::assets::icrc::history::TransferIdentity;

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
            spender: None,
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
    }

    /// A `transfer_from` is recorded with its spender and its own block type,
    /// and it is the plan's transfer only when the spender is the plan's.
    #[test]
    fn a_transfer_from_matches_only_with_its_spender() {
        let plain = identity();
        let spender = Account {
            owner: owner(3),
            subaccount: None,
        };
        let mut pulled = plain.clone();
        pulled.spender = Some(spender);

        let mut block = block_of(&plain);
        block.insert("btype".to_owned(), ICRC3Value::Text("2xfer".to_owned()));
        let by_spender = with_tx(block.clone(), |tx| {
            tx.insert("spender".to_owned(), account(&spender));
        });
        let by_another = with_tx(block, |tx| {
            tx.insert(
                "spender".to_owned(),
                account(&Account {
                    owner: owner(4),
                    subaccount: None,
                }),
            );
        });

        assert!(block_matches(&by_spender, &pulled));
        assert!(!block_matches(&by_another, &pulled));
        // A transfer the sender made itself is not the one pulled for it,
        // and a pulled one is not the sender's own.
        assert!(!block_matches(&ICRC3Value::Map(block_of(&plain)), &pulled));
        assert!(!block_matches(&by_spender, &plain));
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
}
