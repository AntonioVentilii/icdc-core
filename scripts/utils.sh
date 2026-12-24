#!/usr/bin/env bash

set -euo pipefail

# Common utility functions for scripts

# Default network
NETWORK="local"

# Acceptable networks
ACCEPTABLE_NETWORKS=("local" "staging" "ic")

# Function to check if the network is acceptable
check_network() {
  local requested_network=$1

  # Remove leading dashes if any
  requested_network=${requested_network#--}

  if [[ -z "$requested_network" ]]; then
    return 0
  fi

  for net in "${ACCEPTABLE_NETWORKS[@]}"; do
    if [[ "$net" == "$requested_network" ]]; then
      NETWORK="$requested_network"
      return 0
    fi
  done

  echo "Error: Network '$requested_network' is not supported. Acceptable networks are: ${ACCEPTABLE_NETWORKS[*]}"
  exit 1
}

# Stops the script when a canister refused a call. `dfx canister call` exits 0 on an `Err` answer,
# which is a value like any other to it. `accepted` names an error that means the work was already
# done, so that a second run goes on.
# Usage: ensure_accepted WHAT ANSWER [ACCEPTED_ERROR]
ensure_accepted() {
  local what=$1 answer=$2 accepted=${3:-}

  [[ "$answer" == *"Err"* ]] || return 0
  [[ -z "$accepted" || "$answer" != *"$accepted"* ]] || return 0
  echo "ERROR: $what was refused: $answer" >&2
  exit 1
}

# Parse basic arguments to find network
while [[ $# -gt 0 ]]; do
  case $1 in
  local | staging | ic)
    NETWORK="$1"
    shift
    ;;
  --local)
    NETWORK="local"
    shift
    ;;
  --staging)
    NETWORK="staging"
    shift
    ;;
  --ic)
    NETWORK="ic"
    shift
    ;;
  *)
    # Check if it's an invalid network argument
    if [[ "$1" == --* ]]; then
      check_network "${1#--}"
    fi
    shift
    ;;
  esac
done

# Final validation (in case it was set directly but incorrectly, or not caught by loop)
check_network "$NETWORK"

export NETWORK
echo "Using network: $NETWORK"
