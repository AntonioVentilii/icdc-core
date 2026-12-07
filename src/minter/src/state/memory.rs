use core::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

use shared::types::minter::{Config, MintRequest};

thread_local! {
    pub static CONFIG: RefCell<Option<Config>> = const { RefCell::new(None) };
    /// The mint requests of the last `MINT_REQUEST_RETENTION_NS`, by their
    /// key. Persisted. A request older than that is refused, so dropping its
    /// record cannot let it mint again.
    pub static MINT_REQUESTS: RefCell<BTreeMap<String, MintRequest>> = const { RefCell::new(BTreeMap::new()) };
    /// Keys of the mints awaiting the ledger right now. **Not** persisted: an
    /// upgrade drops the suspended calls with it.
    pub(crate) static MINTS_IN_FLIGHT: RefCell<BTreeSet<String>> = const { RefCell::new(BTreeSet::new()) };
}
