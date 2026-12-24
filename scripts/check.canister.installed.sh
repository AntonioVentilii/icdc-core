#!/usr/bin/env bash
set -euo pipefail

print_help() {
  cat <<-EOF

		Checks whether a canister has a WASM module installed.

		The script exits with code:
		  0  if the canister is installed (Module hash present)
		  1  if the canister is not installed or doesn't exist
	EOF

  print_usage
}

print_usage() {
  cat <<-EOF

		Usage:
		  $(basename "$0") <CANISTER_NAME> <NETWORK>

		Example:
		  $(basename "$0") ledger local
	EOF
}

[[ "${1:-}" != "--help" ]] || {
  print_help
  exit 0
}

if (($# != 2)); then
  echo "ERROR: Expected 2 arguments." >&2
  print_usage
  exit 1
fi

CANISTER_NAME="$1"
NETWORK="$2"

# A canister that does not exist, or is unreachable on this network, counts as not installed.
STATUS="$(dfx canister status "$CANISTER_NAME" --network "$NETWORK" 2>/dev/null)" || exit 1

MODULE_HASH="$(awk -F': ' '/Module hash/ {print $2}' <<<"$STATUS")"
[[ -n "$MODULE_HASH" && "$MODULE_HASH" != "None" ]]
