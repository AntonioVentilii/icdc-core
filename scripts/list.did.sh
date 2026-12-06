#!/usr/bin/env bash
set -euo pipefail

print_help() {
  cat <<-EOF

	Prints the canisters built from this repository with their candid file, one
	per line as \`<canister><TAB><path>\`: the \`.canisters[].candid\` entries of
	dfx.json that live under \`src/\`. Downloaded interfaces (the ledgers) are left
	out.

	Usage:
	  scripts/list.did.sh [REVISION]

	  REVISION   Read dfx.json at this git revision instead of the working tree.

	EOF
}

[[ "${1:-}" != "--help" ]] || {
  print_help
  exit 0
}

REVISION="${1:-}"

dfx_json() {
  [[ -n "$REVISION" ]] || {
    cat dfx.json
    return
  }
  git show "$REVISION:dfx.json"
}

candid_files="$(dfx_json | jq -r '.canisters | to_entries[] | select(.value.candid? // "" | startswith("src/")) | "\(.key)\t\(.value.candid)"')"

[[ -n "$candid_files" ]] || {
  echo "error: no source candid files in dfx.json${REVISION:+ at $REVISION} (.canisters[].candid under src/)." >&2
  exit 1
}

echo "$candid_files"
