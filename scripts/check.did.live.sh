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
	  - From that commit on, every change to the interface that is not a subtype
	    of the one before it must be marked breaking by its own commit, in
	    Conventional Commits form: a '!' before the colon of its subject, or a
	    \`BREAKING CHANGE:\` footer. A pull request that breaks an interface
	    cannot merge without both (\`scripts/check.did.compat.sh\`), so a
	    declared break was reviewed as one. A marker on an unrelated commit
	    never covers a break made elsewhere.

	Every interface is parsed before it is compared, so a file that does not
	parse stops the check (the working tree) or is skipped (the installed one)
	instead of being read as a break.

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

# Whether $1 parses as a Candid interface. `didc check` also fails on a file it
# cannot read, so every file is checked here first and a failure to parse is
# never taken for an incompatible interface.
parses() {
  didc check "$1" "$1" >/dev/null 2>&1
}

# Whether $1 is a Candid subtype of $2, both already known to parse.
subtype() {
  didc check "$1" "$2" >/dev/null 2>&1
}

equivalent() {
  parses "$1" && subtype "$1" "$2" && subtype "$2" "$1"
}

marked_breaking() {
  local message
  message="$(git log -1 --format=%B "$1")"
  grep -qE "$BREAKING_SUBJECT" <<<"$(head -n 1 <<<"$message")" || grep -qE "$BREAKING_FOOTER" <<<"$message"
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

# Walks the interface at $2 from commit $1 to the working tree, one change at a
# time, and requires every change that breaks the one before it to be marked
# breaking itself. Prints the marked commits, or the first change that breaks
# without a marker (or cannot be read) and returns 1.
breaks_declared() {
  local since="$1" path="$2" commit marked=()
  git show "$since:$path" >"$work/previous.did"
  while read -r commit; do
    if ! git show "$commit:$path" >"$work/current.did" 2>/dev/null || ! parses "$work/current.did"; then
      echo "$(git log -1 --format='%h %s' "$commit") leaves no readable interface"
      return 1
    fi
    if ! subtype "$work/current.did" "$work/previous.did"; then
      if ! marked_breaking "$commit"; then
        echo "$(git log -1 --format='%h %s' "$commit") breaks it unmarked"
        return 1
      fi
      marked+=("$(git log -1 --format=%h "$commit")")
    fi
    mv "$work/current.did" "$work/previous.did"
  done < <(git log --reverse --format=%H "$since..HEAD" -- "$path")
  if ! subtype "$path" "$work/previous.did"; then
    echo "an uncommitted change breaks it"
    return 1
  fi
  echo "${marked[*]}"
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

  if ! parses "$path"; then
    echo "error: $path does not parse as a Candid interface." >&2
    exit 1
  fi

  if ! parses "$installed"; then
    echo "  - $canister: skipped (the installed interface does not parse)"
    continue
  fi

  if subtype "$path" "$installed"; then
    echo "  - $canister: compatible"
    continue
  fi

  if ! since="$(deployed_commit "$path" "$installed")"; then
    echo "  - $canister: INCOMPATIBLE, and no commit in the last $MAX_COMMITS has the installed interface"
    undeclared+=("$canister")
    continue
  fi

  if verdict="$(breaks_declared "$since" "$path")"; then
    echo "  - $canister: INCOMPATIBLE, each break declared breaking by its own commit: $verdict (installed: ${since:0:12})"
    declared+=("$canister")
  else
    echo "  - $canister: INCOMPATIBLE since the installed ${since:0:12}: $verdict"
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
