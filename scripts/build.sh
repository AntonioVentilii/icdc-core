#!/usr/bin/env bash
set -euo pipefail

RELEASE_DIR=target/wasm32-unknown-unknown/release

# Read first, so a failure stops the script instead of building nothing.
canisters="$(scripts/list.did.sh)"

while IFS=$'\t' read -r canister _; do
  cargo build --locked --target wasm32-unknown-unknown --release -p "$canister" </dev/null
  # Cargo names the artifact after the crate, with `_` where the package has `-`.
  wasm="$RELEASE_DIR/${canister//-/_}.wasm"
  gzip -c "$wasm" >"$wasm.gz"
done <<<"$canisters"

# Download dependencies for integration tests
./scripts/download.ledger.sh
./scripts/download.icp.sh
./scripts/download.xrc_mock.sh
