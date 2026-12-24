#!/usr/bin/env bash

source "$(dirname "$0")/utils.sh" "$@"
source "$(dirname "$0")/init.common.sh"
source "$(dirname "$0")/init.market.common.sh"

# Seeds ICP / TESTICP / TICRC1 (Settlement or Playground domain) liquidity on
# every active market with a RANDOM mid. Token is chosen via the TOKEN env var.
# Shared logic lives in init.market.common.sh.

resolve_maker_identity

TOKEN=${TOKEN:-TESTICP}

if [[ "$TOKEN" == "ICP" ]]; then
  TARGET_SYMBOL=$ICP_SYMBOL
  TARGET_LEDGER=$ICP_LEDGER
  TARGET_DECIMALS=$ICP_DECIMALS
  TARGET_FEE=$DEFAULT_LEDGER_FEE
  TARGET_DOMAIN="opt variant { Settlement }"
elif [[ "$TOKEN" == "TICRC1" ]]; then
  TARGET_SYMBOL=$TICRC1_SYMBOL
  TARGET_LEDGER=$TICRC1_LEDGER
  TARGET_DECIMALS=$TICRC1_DECIMALS
  TARGET_FEE=$DEFAULT_LEDGER_FEE
  TARGET_DOMAIN="opt variant { Playground }"
else
  TARGET_SYMBOL=$TESTICP_SYMBOL
  TARGET_LEDGER=$TESTICP_LEDGER
  TARGET_DECIMALS=$TESTICP_DECIMALS
  TARGET_FEE=$DEFAULT_LEDGER_FEE
  TARGET_DOMAIN="opt variant { Playground }"
fi

echo "Using token: $TARGET_SYMBOL (${TARGET_DOMAIN})"

# --- 1. FETCH + PARSE ACTIVE MARKETS ---
# Set before the trap, which may run before the fetch has created any of them.
TMP_TITLES="" TMP_SCALAR="" TMP_CAT_INFO=""
trap cleanup_market_tmps EXIT
fetch_and_parse_markets || exit 0

# --- 2. REQUIRED COLLATERAL ---
REQ_BASE_UNITS=$(compute_required_base_units "$TARGET_DECIMALS")
echo "Required $TARGET_SYMBOL: $REQ_BASE_UNITS ledger base units"

# --- 3. BALANCE CHECK (top up from faucet until sufficient) ---
echo "Checking balance..."
CUR_BAL_BASE=$(read_ledger_balance "$TARGET_LEDGER" "$MY_PRINCIPAL")
echo "Current balance: $CUR_BAL_BASE base units"

# Asks the faucet for the token in use, once. The faucet pays TESTICP to an account identifier and
# TICRC1 to a principal, and gives out nothing else.
top_up_from_faucet() {
  case "$TARGET_SYMBOL" in
  "$TESTICP_SYMBOL")
    [[ -n "$MY_ACCOUNT_ID" ]] || {
      echo "Error: could not determine the account ID of $MY_PRINCIPAL, which the faucet pays $TESTICP_SYMBOL to." >&2
      return 1
    }
    dfx canister call "$FAUCET_CANISTER" transfer_icp "(\"$MY_ACCOUNT_ID\")" --network "$NETWORK" --identity default
    ;;
  "$TICRC1_SYMBOL")
    dfx canister call "$FAUCET_CANISTER" transfer_icrc1 "(principal \"$MY_PRINCIPAL\")" --network "$NETWORK" --identity default
    ;;
  *)
    echo "Error: no faucet gives out $TARGET_SYMBOL. Fund $MY_PRINCIPAL first." >&2
    return 1
    ;;
  esac
}

# The faucet pays a little at a time, so it is asked again until the balance is enough, up to a
# limit: an empty faucet must not keep the script running for good.
MAX_TOP_UPS=60
for ((top_ups = 0; CUR_BAL_BASE < REQ_BASE_UNITS; top_ups++)); do
  ((top_ups < MAX_TOP_UPS)) || {
    echo "Error: still $CUR_BAL_BASE of $REQ_BASE_UNITS base units after $MAX_TOP_UPS top-ups." >&2
    exit 1
  }

  echo "Current balance ($CUR_BAL_BASE) is less than required ($REQ_BASE_UNITS). Topping up from faucet..."
  top_up_from_faucet

  echo "Waiting 5 seconds for balance to update..."
  sleep 5
  CUR_BAL_BASE=$(read_ledger_balance "$TARGET_LEDGER" "$MY_PRINCIPAL")
done

echo "Balance sufficient ($CUR_BAL_BASE base units)."

# --- 4. DEPOSIT COLLATERAL ---
deposit_all_collateral "$TARGET_SYMBOL" "$TARGET_LEDGER" "$TARGET_FEE" "$TARGET_DOMAIN" "$CUR_BAL_BASE"

# --- 5. PLACE ORDERS (random mid) ---
place_scalar_orders_random
place_categorical_orders_random

echo "Finished."
