#!/usr/bin/env bash

# What the scripts that build install arguments share about vUSD, sourced by them. The clearing
# reads amounts of the vUSD ledger, so the figures given to the two must agree.
export VUSD_SYMBOL="vUSD"
export VUSD_DECIMALS=8

# Prints the canister id of the vUSD ledger on a network, or says what is missing and fails.
# Usage: vusd_ledger_id NETWORK
vusd_ledger_id() {
  local id
  if [[ "$1" == "local" ]]; then
    id="$(dfx canister id ledger --network "$1" 2>/dev/null || true)"
  else
    id="$(jq -re ".ledger.\"$1\"" canister_ids.json 2>/dev/null || true)"
  fi
  if [[ -z "$id" ]]; then
    echo "ERROR: Cannot resolve canister id for 'ledger' on network '$1'." >&2
    echo "       Deploy the ledger (vUSD) first: the clearing, the minter and the index name it." >&2
    return 1
  fi
  echo "$id"
}
