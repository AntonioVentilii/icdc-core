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

# Every argument names the network, with or without leading dashes; the last one wins.
for arg in "$@"; do
  check_network "$arg"
done

export NETWORK
echo "Using network: $NETWORK"
