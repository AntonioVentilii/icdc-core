#!/usr/bin/env bash
set -euo pipefail

print_help() {
  cat <<-EOF

	Prints the candid files of the canisters built from this repository, one per
	line: the \`.canisters[].candid\` entries of dfx.json that live under \`src/\`.
	Downloaded interfaces (the ledgers) are left out.

	EOF
}

[[ "${1:-}" != "--help" ]] || {
  print_help
  exit 0
}

candid_files="$(jq -r '.canisters[].candid? // empty | select(startswith("src/"))' dfx.json)"

[[ -n "$candid_files" ]] || {
  echo "error: no source candid files in dfx.json (.canisters[].candid under src/)." >&2
  exit 1
}

echo "$candid_files"
