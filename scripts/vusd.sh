#!/usr/bin/env bash

# What the scripts that build install arguments share, sourced by them. The configuration of the
# clearing describes the vUSD ledger, so the symbol and the decimals given to the two are one.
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

# Prints the variant of the install argument of a canister: the one its script was asked for, or, for
# "auto", Upgrade when the canister is installed and Init when it is not.
# Usage: install_variant CANISTER NETWORK [auto|init|upgrade]
install_variant() {
  case "${3:-auto}" in
  init) echo "Init" ;;
  upgrade) echo "Upgrade" ;;
  auto) if scripts/check.canister.installed.sh "$1" "$2"; then echo "Upgrade"; else echo "Init"; fi ;;
  *)
    echo "Usage: $0 [auto|init|upgrade]" >&2
    echo "       mode: auto (default), init, upgrade" >&2
    return 1
    ;;
  esac
}
