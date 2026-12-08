#!/usr/bin/env bash
set -euo pipefail

print_help() {
  cat <<-EOF

	Before a deploy, checks each canister's Candid interface in the working tree
	against the one installed on NETWORK, and decides whether the deploy may
	confirm a breaking change.

	\`dfx deploy\` compares the two itself and, when the new interface is not a
	Candid subtype of the installed one, stops to ask for confirmation, which an
	unattended run can never give. This script makes that decision from the git
	history instead:

	  - The installed interface is read from the canister's \`candid:service\`
	    metadata and compared with \`didc check <new> <installed>\`.
	  - For an incompatible canister, the deployed commit is the newest commit
	    whose committed interface is equivalent to the installed one (each a
	    subtype of the other: dfx strips comments and the init arguments).
	  - The break is declared when a commit after that one that changes the
	    interface is marked breaking in Conventional Commits form: a '!' before
	    the colon of its subject, or a \`BREAKING CHANGE:\` footer. A pull request
	    that breaks an interface cannot merge without both
	    (\`scripts/check.did.compat.sh\`), so a declared break was reviewed as one.

	A canister with no readable installed interface (not installed yet, or the
	read failed) is skipped: the deploy then runs without confirmation and dfx
	still stops on any prompt, so a skip can never let a break through.

	Exit codes:
	  0  every interface is compatible with the installed one: deploy as usual
	  3  some are not, and every such break is declared: the deploy may confirm
	  1  a break is not declared, its deployed commit cannot be found, or the
	     check itself failed: do not deploy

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

# How far back to look for the deployed commit of an interface.
MAX_COMMITS=500

# A breaking change in Conventional Commits form, as the pr-title check reads it.
BREAKING_SUBJECT='^[a-z]+(\([^)]*\))?!: '
BREAKING_FOOTER='^BREAKING[ -]CHANGE: '

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

equivalent() {
  didc check "$1" "$2" >/dev/null 2>&1 && didc check "$2" "$1" >/dev/null 2>&1
}

# The newest commit whose committed interface at $1 is equivalent to the file $2.
deployed_commit() {
  local path="$1" installed="$2" commit
  while read -r commit; do
    git show "$commit:$path" >"$work/candidate.did" 2>/dev/null || continue
    if equivalent "$work/candidate.did" "$installed"; then
      echo "$commit"
      return 0
    fi
  done < <(git log --max-count="$MAX_COMMITS" --format=%H -- "$path")
  return 1
}

# Whether a commit after $1 that changes $2 is marked breaking.
break_declared() {
  local since="$1" path="$2" commit message
  while read -r commit; do
    message="$(git log -1 --format=%B "$commit")"
    if grep -qE "$BREAKING_SUBJECT" <<<"$(head -n 1 <<<"$message")" || grep -qE "$BREAKING_FOOTER" <<<"$message"; then
      echo "$commit"
      return 0
    fi
  done < <(git log --format=%H "$since..HEAD" -- "$path")
  return 1
}

# Read first, so a failure stops the script instead of checking nothing.
canisters="$("$(dirname "$0")/list.did.sh")"

echo "Comparing candid interfaces against the canisters installed on: $NETWORK"

declared=()
undeclared=()
while IFS=$'\t' read -r -u 3 canister path; do
  installed="$work/$canister.installed.did"
  if ! dfx canister --network "$NETWORK" metadata "$canister" candid:service >"$installed" 2>/dev/null || [[ ! -s "$installed" ]]; then
    echo "  - $canister: skipped (no readable installed interface)"
    continue
  fi

  if didc check "$path" "$installed" >/dev/null 2>&1; then
    echo "  - $canister: compatible"
    continue
  fi

  if ! since="$(deployed_commit "$path" "$installed")"; then
    echo "  - $canister: INCOMPATIBLE, and no commit in the last $MAX_COMMITS has the installed interface"
    undeclared+=("$canister")
    continue
  fi

  if marker="$(break_declared "$since" "$path")"; then
    echo "  - $canister: INCOMPATIBLE, declared breaking by $(git log -1 --format='%h %s' "$marker") (installed: ${since:0:12})"
    declared+=("$canister")
  else
    echo "  - $canister: INCOMPATIBLE, and no commit since the installed ${since:0:12} declares it breaking"
    undeclared+=("$canister")
  fi
done 3<<<"$canisters"

if ((${#undeclared[@]})); then
  {
    echo
    echo "ERROR: These interfaces break the installed ones without a declared breaking change:"
    printf '  - %s\n' "${undeclared[@]}"
    echo "Check who calls them, then deploy by hand: Actions, Deploy, Run workflow, with force."
  } >&2
  exit 1
fi

if ((${#declared[@]})); then
  echo "Every break is declared: the deploy may confirm it."
  exit 3
fi

echo "All candid interfaces are compatible with the installed ones."
