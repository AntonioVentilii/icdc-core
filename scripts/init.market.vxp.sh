#!/usr/bin/env bash

source "$(dirname "$0")/utils.sh" "$@"
source "$(dirname "$0")/init.common.sh"
source "$(dirname "$0")/init.market.common.sh"

# Seeds VXP (ViciXp domain) liquidity on the active Binary and Categorical markets
# of that domain with a mid drawn per market.
# For consensus-driven mids (e.g. the Vici World Cup deck) see
# init.market.vxp.worldcup.sh. Shared logic lives in init.market.common.sh.

resolve_maker_identity

TARGET_DOMAIN="opt variant { ViciXp }"

# --- 1. FETCH + PARSE ACTIVE MARKETS ---
trap cleanup_market_tmps EXIT
fetch_and_parse_markets || exit 0

# --- 2. REQUIRED COLLATERAL ---
REQ_BASE_UNITS=$(compute_required_base_units "$VICI_XP_DECIMALS")
echo "Required $VICI_XP_SYMBOL: $REQ_BASE_UNITS ledger base units"

# --- 3. BALANCE CHECK (no faucet for VXP) AND DEPOSIT ---
deposit_vxp "$REQ_BASE_UNITS" "$TARGET_DOMAIN"

# --- 4. PLACE ORDERS (random mid) ---
place_scalar_orders_random
place_categorical_orders_random

echo "Finished."
