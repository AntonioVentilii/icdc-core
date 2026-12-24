use core::str::from_utf8;
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, PoisonError, RwLock},
};

use candid::{
    decode_one, encode_args, encode_one, utils::ArgumentEncoder, CandidType, Deserialize, Principal,
};
use pocket_ic::PocketIc;

/// Process-wide cache of WASM file contents, keyed by absolute path.
///
/// `cargo test` reuses a single test process for all tests in a binary,
/// and `TestSetup::default()` is called by every integration test in
/// `tests/it`. Reading the same 4 WASM files (`clearing`, `registry`,
/// `minter`, and `target/ic/ledger.wasm` for three ledgers) from disk
/// for ~90 tests adds up to non-trivial latency.
///
/// We cache the bytes behind an `Arc` so the original allocation lives
/// only once; `pic.install_canister` still requires `Vec<u8>` so each
/// caller does a single clone of the bytes, but the disk IO and the
/// initial allocation are amortised across the whole test binary.
///
/// `RwLock` is preferred over `Mutex` because lookups vastly outnumber
/// inserts. `PoisonError` is recovered with `into_inner()` so a single
/// panicking test does not cascade into unrelated failures in other
/// tests that share the same `cargo test` process.
static WASM_CACHE: RwLock<Option<HashMap<String, Arc<Vec<u8>>>>> = RwLock::new(None);

fn cached_wasm_bytes(path: &str) -> Arc<Vec<u8>> {
    {
        let read_guard = WASM_CACHE.read().unwrap_or_else(PoisonError::into_inner);
        if let Some(bytes) = read_guard.as_ref().and_then(|map| map.get(path)) {
            return bytes.clone();
        }
    }

    let bytes = Arc::new(
        fs::read(path).unwrap_or_else(|_| panic!("Could not find the backend wasm: {path}")),
    );

    let mut write_guard = WASM_CACHE.write().unwrap_or_else(PoisonError::into_inner);
    let map = write_guard.get_or_insert_with(HashMap::new);
    map.entry(path.to_owned())
        .or_insert_with(|| bytes.clone())
        .clone()
}

/// Common methods for interacting with a canister using `PocketIc`.
pub trait PicCanisterTrait {
    /// A shared `PocketIc` instance.
    ///
    /// Note: `PocketIc` uses interior mutability for query and update calls.  No external mut
    /// annotation or locks appear to be necessary.
    fn pic(&self) -> Arc<PocketIc>;

    /// The ID of this canister.
    fn canister_id(&self) -> Principal;

    /// Makes an update call to the canister.
    fn update<T, A>(&self, caller: Principal, method: &str, arg: A) -> Result<T, String>
    where
        T: for<'a> Deserialize<'a> + CandidType,
        A: ArgumentEncoder,
    {
        let bytes = self
            .pic()
            .update_call(
                self.canister_id(),
                caller,
                method,
                encode_args(arg).unwrap(),
            )
            .map_err(|e| {
                format!(
                    "Update call error. RejectionCode: {:?}, Error: {}",
                    e.reject_code, e.reject_message
                )
            })?;
        decode_one(&bytes).map_err(|e| format!("Decoding failed: {e}"))
    }

    /// Makes a query call to the canister.
    fn query<T, A>(&self, caller: Principal, method: &str, arg: A) -> Result<T, String>
    where
        T: for<'a> Deserialize<'a> + CandidType,
        A: ArgumentEncoder,
    {
        let bytes = self
            .pic()
            .query_call(
                self.canister_id(),
                caller,
                method,
                encode_args(arg).unwrap(),
            )
            .map_err(|e| {
                format!(
                    "Query call error. RejectionCode: {:?}, Error: {}",
                    e.reject_code, e.reject_message
                )
            })?;
        decode_one(&bytes).map_err(|_| "Decoding failed".to_owned())
    }

    fn workspace_dir() -> PathBuf {
        let output = Command::new(env!("CARGO"))
            .arg("locate-project")
            .arg("--workspace")
            .arg("--message-format=plain")
            .output()
            .unwrap()
            .stdout;
        let cargo_path = Path::new(from_utf8(&output).unwrap().trim());
        cargo_path.parent().unwrap().to_path_buf()
    }

    /// The path to a typical Cargo Wasm build.
    fn cargo_wasm_path(name: &str) -> String {
        let workspace_dir = Self::workspace_dir();
        workspace_dir
            .join("target/wasm32-unknown-unknown/release")
            .join(name)
            .with_extension("wasm")
            .to_str()
            .unwrap()
            .to_owned()
    }
}

/// A typical canister running on `PocketIC`.
pub struct PicCanister {
    pub pic: Arc<PocketIc>,
    pub canister_id: Principal,
}

impl PicCanisterTrait for PicCanister {
    /// The shared `PocketIc` instance.
    fn pic(&self) -> Arc<PocketIc> {
        self.pic.clone()
    }

    /// The ID of this canister.
    fn canister_id(&self) -> Principal {
        self.canister_id
    }
}

/// Canister installer, using the builder pattern, for use in test environmens using `PocketIC`.
///
/// # Example
/// For a default test environment:
/// ```
/// let pic_canister = BackendBuilder::default().deploy();
/// ```
/// To add a backend canister to an existing `PocketIC`:
/// ```
/// let pic = PocketIc::new();
/// let canister_id = BackendBuilder::default().deploy_to(&pic);
/// ```
/// To redeploy an existing canister:
/// ```
/// // First deployment:
/// let (pic, canister_id) = BackendBuilder::default().deploy();
/// // Subsequent deployment:
/// let canister_id = BackendBuilder::default().with_canister(canister_id).deploy_to(&pic);
/// ```
/// To customise the deployment, use the `.with_*` modifiers.  E.g.:
/// ```
/// let (pic, canister_id) = BackendBuilder::default()
///    .with_wasm("path/to/ic_chainfusion_signer.wasm")
///    .with_arg(vec![1, 2, 3])
///    .with_controllers(vec![Principal::from_text("controller").unwrap()])
///    .with_cycles(1_000_000_000_000)
///    .deploy();
/// ```
#[derive(Debug)]
pub struct PicCanisterBuilder {
    /// Canister ID of the backend canister.  If not set, a new canister will be created.
    pub canister_id: Option<Principal>,
    /// Cycles to add to the backend canister.
    pub cycles: u128,
    /// Path to the backend wasm file.
    pub wasm_path: String,
    /// Argument to pass to the backend canister.
    pub arg: Vec<u8>,
    /// Controllers of the backend canister.
    ///
    /// If the list is not specified, controllers will be unchnaged from the `PocketIc` defaults.
    pub controllers: Option<Vec<Principal>>,
}

impl PicCanisterBuilder {
    /// The default number of cycles to add to the backend canister on deployment.
    ///
    /// To override, please use `with_cycles()`.
    pub const DEFAULT_CYCLES: u128 = 2_000_000_000_000;

    /// The default argument to pass to the backend canister:  `()`.
    ///
    /// To override, please use `with_arg()`.
    pub fn default_arg() -> Vec<u8> {
        encode_one(()).unwrap()
    }

    pub fn new(wasm_name: &str) -> Self {
        Self {
            wasm_path: PicCanister::cargo_wasm_path(wasm_name),
            ..Self::default()
        }
    }

    /// A canister whose WASM the build downloads to `target/ic`.
    pub fn downloaded(wasm: &str) -> Self {
        Self {
            wasm_path: PicCanister::workspace_dir()
                .join("target/ic")
                .join(wasm)
                .to_string_lossy()
                .to_string(),
            ..Self::default()
        }
    }

    /// Sets a custom argument for the backend canister.
    pub fn with_arg(mut self, arg: Vec<u8>) -> Self {
        self.arg = arg;
        self
    }

    /// Sets custom controllers for the backend canister.
    pub fn with_controllers(mut self, controllers: Vec<Principal>) -> Self {
        self.controllers = Some(controllers);
        self
    }

    /// Installs on a canister that already exists.
    pub fn with_canister(mut self, canister_id: Principal) -> Self {
        self.canister_id = Some(canister_id);
        self
    }

    /// Sets the cycles the canister starts with.
    pub fn with_cycles(mut self, cycles: u128) -> Self {
        self.cycles = cycles;
        self
    }

    /// Reads the backend Wasm bytes, going through the process-wide
    /// `WASM_CACHE` so each path is only read from disk once per
    /// `cargo test` binary.
    fn wasm_bytes(&self) -> Vec<u8> {
        let bytes = cached_wasm_bytes(&self.wasm_path);
        Vec::clone(&bytes)
    }

    /// Get or create canister.
    fn canister_id(&mut self, pic: &PocketIc) -> Principal {
        if let Some(canister_id) = self.canister_id {
            canister_id
        } else {
            let canister_id = pic.create_canister();
            self.canister_id = Some(canister_id);
            canister_id
        }
    }

    /// Add cycles to the backend canister.
    fn add_cycles(&mut self, pic: &PocketIc) {
        if self.cycles > 0 {
            let canister_id = self.canister_id(pic);
            pic.add_cycles(canister_id, self.cycles);
        }
    }

    /// Install the backend canister.
    fn install(&mut self, pic: &PocketIc) {
        let wasm_bytes = self.wasm_bytes();
        let canister_id = self.canister_id(pic);
        let arg = self.arg.clone();
        pic.install_canister(canister_id, wasm_bytes, arg, None);
    }

    /// Set controllers of the backend canister.
    fn set_controllers(&mut self, pic: &PocketIc) {
        if let Some(controllers) = self.controllers.clone() {
            let canister_id = self.canister_id(pic);
            pic.set_controllers(canister_id, None, controllers)
                .expect("Test setup error: Failed to set controllers");
        }
    }

    /// Setup the backend canister.
    pub fn deploy_to(mut self, pic: &Arc<PocketIc>) -> PicCanister {
        let canister_id = if let Some(id) = self.canister_id {
            if !pic.canister_exists(id) {
                pic.create_canister_with_id(None, None, id)
                    .expect("Failed to create canister with pre-assigned ID");
            }
            id
        } else {
            pic.create_canister()
        };
        self.canister_id = Some(canister_id);

        self.add_cycles(pic);
        self.install(pic);
        self.set_controllers(pic);
        PicCanister {
            pic: pic.clone(),
            canister_id,
        }
    }
}

impl Default for PicCanisterBuilder {
    fn default() -> Self {
        Self {
            canister_id: None,
            cycles: Self::DEFAULT_CYCLES,
            wasm_path: "unspecified.wasm".to_owned(),
            arg: Self::default_arg(),
            controllers: None,
        }
    }
}
