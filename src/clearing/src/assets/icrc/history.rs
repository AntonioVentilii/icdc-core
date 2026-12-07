//! Finds one transfer in a ledger's block log.
//!
//! A transfer whose answer was lost is neither assumed done nor assumed
//! failed: the ledger's history says which. A ledger is read through what it
//! offers ([`LedgerHistory`]): the ICRC-3 block log, or the ICP ledger's
//! `query_blocks`. The search follows the ledger's archives, runs in bounded
//! passes and reports how far it got, so a plan can continue it later from the
//! same block.

mod icp;
mod icrc3;

use std::collections::BTreeMap;

use candid::{CandidType, Principal};
use ic_cdk::call::Call;
use icrc_ledger_types::icrc1::account::Account;
use serde::Deserialize;
use shared::types::asset::errors::AssetError;

use super::handler::{
    map_ledger_call_failed, LEDGER_CALL_CODE_CANDID_DECODE, LEDGER_CALL_CODE_MALFORMED_HISTORY,
};
use crate::{
    memory::{ledger_history, note_ledger_history},
    types::payment::LedgerHistory,
};

const ICRC1_SUPPORTED_STANDARDS: &str = "icrc1_supported_standards";

/// The name under which a ledger declares its ICRC-3 block log.
const ICRC3_STANDARD: &str = "ICRC-3";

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
    /// The account whose allowance was spent, for a `transfer_from`; `None`
    /// matches only a transfer its sender made itself.
    pub spender: Option<Account>,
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

/// What one request to a ledger, and to the archives it pointed at, returned.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Page {
    /// The length of the ledger's block log.
    log_length: u64,
    /// For each block returned, by its index, whether it records the
    /// transfer searched for.
    matches: BTreeMap<u64, bool>,
}

fn malformed(method: &str, message: &str) -> AssetError {
    AssetError::CallError {
        method: method.to_owned(),
        code: LEDGER_CALL_CODE_MALFORMED_HISTORY,
        message: message.to_owned(),
    }
}

/// Searches the blocks of a page in order from `next_block` and stops at the
/// first gap: a block that was not returned has not been searched. Returns
/// the block holding the transfer, if one does, and the first block not
/// searched.
fn search_page(mut next_block: u64, matches: &BTreeMap<u64, bool>) -> (Option<u64>, u64) {
    while let Some(is_the_transfer) = matches.get(&next_block) {
        if *is_the_transfer {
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
fn ensure_log_reaches(method: &str, next_block: u64, log_length: u64) -> Result<(), AssetError> {
    if log_length < next_block {
        return Err(malformed(
            method,
            "the ledger's log is shorter than a block it returned earlier",
        ));
    }
    Ok(())
}

/// One entry of a ledger's `icrc1_supported_standards`.
#[derive(CandidType, Deserialize)]
struct SupportedStandard {
    name: String,
}

async fn declares_icrc3(ledger: Principal) -> Result<bool, AssetError> {
    let response = Call::bounded_wait(ledger, ICRC1_SUPPORTED_STANDARDS)
        .await
        .map_err(|e| map_ledger_call_failed(ICRC1_SUPPORTED_STANDARDS, e))?;

    let (standards,) = response
        .candid_tuple::<(Vec<SupportedStandard>,)>()
        .map_err(|e| AssetError::CallError {
            method: ICRC1_SUPPORTED_STANDARDS.to_owned(),
            code: LEDGER_CALL_CODE_CANDID_DECODE,
            message: e.to_string(),
        })?;
    Ok(standards
        .iter()
        .any(|standard| standard.name == ICRC3_STANDARD))
}

/// How the history of `ledger` is read, from what the ledger itself offers.
///
/// A ledger that lists ICRC-3 among its standards is read through
/// `icrc3_get_blocks`. Otherwise one that answers `query_blocks` as the ICP
/// ledger does is read through that. The answer is kept per ledger, so the
/// ledger is asked once. A ledger that offers neither gets
/// [`AssetError::LedgerHistoryUnsupported`], which is not kept: the ledger is
/// asked again next time, since an upgrade may add what is missing.
pub async fn resolve_history(ledger: Principal) -> Result<LedgerHistory, AssetError> {
    if let Some(history) = ledger_history(&ledger) {
        return Ok(history);
    }

    let history = if declares_icrc3(ledger).await? {
        LedgerHistory::Icrc3
    } else {
        icp::query_blocks(ledger, 0, 0).await.map_err(|e| {
            AssetError::LedgerHistoryUnsupported {
                reason: format!(
                    "the ledger does not list {ICRC3_STANDARD} in {ICRC1_SUPPORTED_STANDARDS} and \
                     did not answer {}: {e:?}",
                    icp::QUERY_BLOCKS
                ),
            }
        })?;
        LedgerHistory::IcpQueryBlocks
    };
    note_ledger_history(ledger, history);
    Ok(history)
}

async fn read_page(
    ledger: Principal,
    history: LedgerHistory,
    identity: &TransferIdentity,
    start: u64,
) -> Result<Page, AssetError> {
    match history {
        LedgerHistory::Icrc3 => icrc3::read_page(ledger, identity, start).await,
        LedgerHistory::IcpQueryBlocks => icp::read_page(ledger, identity, start).await,
    }
}

fn method_of(history: LedgerHistory) -> &'static str {
    match history {
        LedgerHistory::Icrc3 => icrc3::ICRC3_GET_BLOCKS,
        LedgerHistory::IcpQueryBlocks => icp::QUERY_BLOCKS,
    }
}

/// Searches the history of `ledger` for the transfer `identity` describes,
/// from block `from_block` on.
///
/// The pass ends when it finds the transfer, when it has searched every block
/// the ledger has, or when it has used its requests; [`HistoryScan`] says
/// which, and where a later pass continues.
pub async fn find_transfer(
    ledger: Principal,
    identity: &TransferIdentity,
    from_block: u64,
) -> Result<HistoryScan, AssetError> {
    let history = resolve_history(ledger).await?;
    let method = method_of(history);
    let mut next_block = from_block;
    let mut requests_made = 0_u32;

    loop {
        let page = read_page(ledger, history, identity, next_block).await?;
        requests_made = requests_made.saturating_add(1);
        ensure_log_reaches(method, next_block, page.log_length)?;

        let (found, searched_to) = search_page(next_block, &page.matches);
        let scan = HistoryScan {
            found: found.map(u128::from),
            next_block: searched_to,
            log_length: page.log_length,
        };
        if scan.found.is_some() || scan.reached_tip() {
            return Ok(scan);
        }
        if searched_to == next_block {
            return Err(malformed(
                method,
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

    use super::{ensure_log_reaches, search_page, HistoryScan};

    #[test]
    fn the_search_stops_at_the_transfer_or_at_the_first_gap() {
        let mut matches = BTreeMap::new();
        matches.insert(10, false);
        matches.insert(11, false);
        // Block 12 was not returned: 13 has not been searched in order.
        matches.insert(13, true);
        assert_eq!(search_page(10, &matches), (None, 12));

        matches.insert(12, false);
        assert_eq!(search_page(10, &matches), (Some(13), 13));
        assert_eq!(search_page(14, &matches), (None, 14));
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
        assert!(ensure_log_reaches("query_blocks", 20, 20).is_ok());
        assert!(ensure_log_reaches("query_blocks", 20, 25).is_ok());
        assert!(ensure_log_reaches("query_blocks", 20, 19).is_err());
    }
}
