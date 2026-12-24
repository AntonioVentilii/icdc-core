#!/bin/bash
set -euo pipefail

# Download ICRC-1 ledger and index canisters (used for vUSD)

DIR=target/ic

if [ ! -d "$DIR" ]; then
  mkdir -p "$DIR"
fi

# dfx.json holds the release, so the ledger the tests install is the one a deploy installs.
url() {
  jq -re ".canisters.$1.$2" dfx.json
}

# Ledger
scripts/download-immutable.sh "$(url ledger wasm)" "$DIR"/ledger.wasm.gz
gunzip --force "$DIR"/ledger.wasm.gz
scripts/download-immutable.sh "$(url ledger candid)" "$DIR"/ledger.did

# Index
scripts/download-immutable.sh "$(url index wasm)" "$DIR"/index.wasm.gz
gunzip --force "$DIR"/index.wasm.gz
scripts/download-immutable.sh "$(url index candid)" "$DIR"/index.did
