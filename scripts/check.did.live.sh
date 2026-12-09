#!/usr/bin/env bash
set -euo pipefail

print_help() {
  cat <<-EOF

	Before a deploy, checks each canister's Candid interface in the working tree
	against the one installed on NETWORK, and names every canister whose new
	interface is not a Candid subtype of the installed one.

	\`dfx deploy\` makes the same comparison and stops to ask for confirmation,
	which an unattended run cannot give, so the run fails on an unreadable
	prompt. This script fails first with a report that says which canisters
	break: a breaking interface is then deployed only by hand, with the force
	tick, by someone who has checked its callers.

	The installed interface is read from the canister's \`candid:service\`
	metadata and compared with \`didc check <new> <installed>\`. Both are parsed
	first, so a file that does not parse is never read as a break. A canister
	with no readable installed interface (not installed yet, or the read failed)
	is skipped: dfx still stops on any prompt, so a skip lets no break through.

	Exit codes:
	  0  every interface is compatible with the installed one
	  2  some interfaces break the installed ones: deploy them only with force
	  1  the check itself failed

	Usage:
	  scripts/check.did.live.sh <NETWORK>

	  NETWORK    The dfx network to read the installed interfaces from (ic, staging).

	EOF
}

[[ "${1:-}" != "--help" ]] || {
  print_help
  exit 0
}

NETWORK="${1:?usage: scripts/check.did.live.sh <NETWORK>}"

command -v didc >/dev/null 2>&1 || {
  echo "error: didc not found in PATH." >&2
  echo "  From the repository root, run: scripts/setup didc" >&2
  exit 1
}

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

# `didc check` also fails on a file it cannot read, so every file is parsed
# first and a failure to parse is never taken for an incompatible interface.
parses() {
  didc check "$1" "$1" >/dev/null 2>&1
}

# Read first, so a failure stops the script instead of checking nothing.
canisters="$("$(dirname "$0")/list.did.sh")"

echo "Comparing candid interfaces against the canisters installed on: $NETWORK"

breaking=()
while IFS=$'\t' read -r -u 3 canister path; do
  installed="$work/$canister.installed.did"
  if ! dfx canister --network "$NETWORK" metadata "$canister" candid:service >"$installed" 2>/dev/null || [[ ! -s "$installed" ]]; then
    echo "  - $canister: skipped (no readable installed interface)"
    continue
  fi

  if ! parses "$path"; then
    echo "error: $path does not parse as a Candid interface." >&2
    exit 1
  fi

  if ! parses "$installed"; then
    echo "  - $canister: skipped (the installed interface does not parse)"
    continue
  fi

  if didc check "$path" "$installed" >"$work/$canister.check.txt" 2>&1; then
    echo "  - $canister: compatible"
  else
    echo "  - $canister: BREAKS the installed interface"
    sed 's/^/      /' "$work/$canister.check.txt"
    breaking+=("$canister")
  fi
done 3<<<"$canisters"

if ((${#breaking[@]})); then
  echo
  echo "These interfaces break the installed ones on $NETWORK:"
  printf '  - %s\n' "${breaking[@]}"
  echo "Check who calls them, then deploy by hand: Actions, Deploy, Run workflow, with force."
  exit 2
fi

echo "All candid interfaces are compatible with the installed ones."
