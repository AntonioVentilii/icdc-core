#!/usr/bin/env bash
set -euo pipefail

echo "Building Index args..."

MODE="${1:-auto}"
case "$MODE" in
auto | init | upgrade) ;;
*)
  echo "Usage: $0 [auto|init|upgrade]"
  echo "       mode: auto (default), init, upgrade"
  exit 1
  ;;
esac

DFX_NETWORK="${DFX_NETWORK:-local}"
echo "Building Index args for network: ${DFX_NETWORK}"

if ! dfx ping "$DFX_NETWORK" >/dev/null 2>&1; then
  echo "ERROR: Unknown DFX network '${DFX_NETWORK:-<unset>}'"
  exit 1
fi

if [[ "$DFX_NETWORK" == "local" ]]; then
  CANISTER_ID_LEDGER="$(dfx canister id ledger)"
else
  CANISTER_ID_LEDGER="$(jq -re ".ledger.\"$DFX_NETWORK\"" canister_ids.json)"
fi

echo "Using Ledger canister ID: $CANISTER_ID_LEDGER"

# Seconds between two polls of the ledger, the same on every network. Each
# poll costs cycles on the index and the ledger even when no block arrived,
# and nothing here reads the index on a path where a minute of lag matters.
RETRIEVE_BLOCKS_INTERVAL_SECONDS=60

if [[ "$MODE" == "upgrade" ]]; then
  VARIANT="Upgrade"
elif [[ "$MODE" == "init" ]]; then
  VARIANT="Init"
else
  if scripts/check.canister.installed.sh index "$DFX_NETWORK"; then
    VARIANT="Upgrade"
  else
    VARIANT="Init"
  fi
fi

ARG_FILE="$(jq -re .canisters.index.init_arg_file dfx.json)"

mkdir -p "$(dirname "$ARG_FILE")"

if [[ "$VARIANT" == "Upgrade" ]]; then

  # Use Upgrade variant: same values, but everything is opt
  cat <<-EOF >"$ARG_FILE"
  (
  	opt variant {
  		Upgrade = record {
  			ledger_id = opt principal "$CANISTER_ID_LEDGER";
  			retrieve_blocks_from_ledger_interval_seconds = opt $RETRIEVE_BLOCKS_INTERVAL_SECONDS
  		}
  	}
  )
EOF

else

  # Original Init variant
  cat <<-EOF >"$ARG_FILE"
  (
  	opt variant {
  		Init = record {
  			ledger_id = principal "$CANISTER_ID_LEDGER";
  			retrieve_blocks_from_ledger_interval_seconds = opt $RETRIEVE_BLOCKS_INTERVAL_SECONDS
  		}
  	}
  )
EOF

fi
