#!/usr/bin/env bash

source "$(dirname "$0")/utils.sh" "$@"

source "$(dirname "$0")/init.common.sh"

PRINCIPAL=$(dfx identity get-principal)

echo "Initializing ICDC Registry on network: $NETWORK"
echo "Registry: $REGISTRY_CANISTER"
echo "Principal: $PRINCIPAL"

# Prints the id of the engine named "Default", or nothing when there is none.
default_engine_id() {
  dfx canister call registry list_engines --query --output json --network "$NETWORK" |
    jq -r '.[] | select(.name == "Default") | .engine_id'
}

# 1. Register default engine with Creator + OracleAdmin roles
echo "Registering default engine..."
REGISTER_RESULT=$(dfx canister call registry register_engine "(record {
    name = \"Default\";
    description = null;
    icon_url = null;
    admins = vec { principal \"$PRINCIPAL\" };
    allowed_roles = vec { variant { Creator }; variant { OracleAdmin } }
})" --network "$NETWORK")

ensure_accepted "The default engine" "$REGISTER_RESULT" EngineAlreadyExists
ENGINE_ID=$(default_engine_id)
if [ -z "$ENGINE_ID" ]; then
  echo "ERROR: No engine is named \"Default\". Response to its registration: $REGISTER_RESULT"
  exit 1
fi
echo "Default engine: $ENGINE_ID"

# 2. Grant Creator role to deploying principal
echo "Granting Creator role..."
GRANT_RESULT=$(dfx canister call registry grant_engine_role "(record {
    engine_id = \"$ENGINE_ID\";
    grantee = principal \"$PRINCIPAL\";
    role = variant { Creator }
})" --network "$NETWORK")
ensure_accepted "The Creator role" "$GRANT_RESULT" RoleAlreadyGranted

# 3. Add Oracle
echo "Adding TRADE_ORACLE..."
ORACLE_RESULT=$(dfx canister call registry add_oracle "(record { 
    oracle_id = \"TRADE_ORACLE\"; 
    metadata = record { 
        name = \"Test Oracle\"; 
        description = opt record { plain = \"Oracle\"; markdown = null; html = null }; 
        website = null 
    }; 
    authorized_principals = vec { principal \"$PRINCIPAL\" } 
})" --network "$NETWORK")
ensure_accepted "The oracle" "$ORACLE_RESULT" OracleAlreadyExists

echo "ICDC Registry initialized successfully."
