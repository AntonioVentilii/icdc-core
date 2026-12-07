use core::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

use shared::types::minter::{Config, MintRequest};

thread_local! {
    pub static CONFIG: RefCell<Option<Config>> = const { RefCell::new(None) };
    /// Every mint request ever accepted, by its key. Persisted, and never
    /// pruned: a key that came back after its record was dropped would mint a
    /// second time.
    pub static MINT_REQUESTS: RefCell<BTreeMap<String, MintRequest>> = const { RefCell::new(BTreeMap::new()) };
    /// Keys of the mints awaiting the ledger right now. **Not** persisted: an
    /// upgrade drops the suspended calls with it.
    pub(crate) static MINTS_IN_FLIGHT: RefCell<BTreeSet<String>> = const { RefCell::new(BTreeSet::new()) };
}
