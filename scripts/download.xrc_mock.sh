#!/bin/bash
set -euo pipefail

# Download DFINITY's mock of the Exchange Rate Canister, which the integration tests of the risk
# price indices run against.

DIR=target/ic

if [ ! -d "$DIR" ]; then
  mkdir -p "$DIR"
fi

VERSION="2026.07.10"

scripts/download-immutable.sh "https://github.com/dfinity/exchange-rate-canister/releases/download/$VERSION/xrc_mock.wasm.gz" "$DIR"/xrc_mock.wasm.gz
gunzip --force "$DIR"/xrc_mock.wasm.gz
