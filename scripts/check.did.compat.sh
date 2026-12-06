#!/usr/bin/env bash
set -euo pipefail

print_help() {
  cat <<-EOF

	Checks that each canister's Candid interface is still backward-compatible
	with a baseline (by default the PR's base branch).

	Every canister of the baseline that has a candid file under \`src/\` in dfx.json
	is paired by name with its candid file in the working tree, and the two are
	compared with \`didc check <new> <old>\`, which succeeds only when <new> is a
	Candid subtype of <old>. Compatible evolutions (adding a new method, adding an
	optional record field, ...) pass; removing a method, changing an existing
	signature or removing the canister fails. Moving a canister's candid file is
	still checked; a canister added since the baseline has nothing to break.

	A failure means the change is BREAKING: the PR must be marked as such with a
	Conventional Commits \`!\` in the title AND a \`BREAKING CHANGE:\` footer in the
	body, after which CI stops requiring compatibility for that PR.

	Usage:
	  scripts/check.did.compat.sh [BASELINE]

	  BASELINE   Git revision to compare against (a ref, branch, or commit SHA).
	             Defaults to \$BASE_REF, then to \`origin/main\`.

	EOF
}

[[ "${1:-}" != "--help" ]] || {
  print_help
  exit 0
}

BASELINE="${1:-${BASE_REF:-origin/main}}"

command -v didc >/dev/null 2>&1 || {
  echo "error: didc not found in PATH." >&2
  echo "  From the repository root, run: scripts/setup didc" >&2
  echo "  (installs the version pinned in dev-tools.json; ensure ~/.local/bin is on PATH)" >&2
  exit 1
}

# Fail loudly if the baseline does not resolve to a commit. Without this an
# unfetched ref or a typoed SHA would make every `git cat-file` below miss, be
# read as "interface absent at baseline", and skip every check: a false green.
BASELINE_COMMIT="$(git rev-parse --verify --quiet "${BASELINE}^{commit}")" || {
  echo "error: baseline '${BASELINE}' does not resolve to a commit." >&2
  echo "  Pass a valid ref/SHA, or fetch it first (e.g. git fetch origin main)." >&2
  exit 1
}

current="$("$(dirname "$0")/list.did.sh")"
baseline="$("$(dirname "$0")/list.did.sh" "$BASELINE_COMMIT")"

old_did="$(mktemp)"
trap 'rm -f "$old_did"' EXIT

echo "Comparing candid interfaces against baseline: $BASELINE"

incompatible=()
checked=0
while IFS=$'\t' read -r -u 3 canister old_path; do
  if ! git cat-file -e "$BASELINE_COMMIT:$old_path" 2>/dev/null; then
    echo "  - $canister: skipped (no committed interface at baseline)"
    continue
  fi

  # Paired by canister name, not by path, so a moved .did is still compared.
  new_path="$(awk -F'\t' -v canister="$canister" '$1 == canister { print $2 }' <<<"$current")"
  if [[ -z "$new_path" || ! -f "$new_path" ]]; then
    echo "  - $canister: REMOVED (the baseline interface has no counterpart)"
    incompatible+=("$canister")
    continue
  fi

  git show "$BASELINE_COMMIT:$old_path" >"$old_did"

  checked=$((checked + 1))
  if didc check "$new_path" "$old_did"; then
    echo "  - $canister ($new_path): compatible"
  else
    echo "  - $canister ($new_path): INCOMPATIBLE (not a subtype of the baseline interface)"
    incompatible+=("$canister")
  fi
done 3<<<"$baseline"

echo "Checked $checked candid interface(s)."

if ((${#incompatible[@]})); then
  {
    echo
    echo "ERROR: The candid interfaces of these canisters are NOT backward-compatible with the baseline:"
    printf '  - %s\n' "${incompatible[@]}"
    cat <<-EOF
	This is a BREAKING change. If it is intentional, declare it on the PR using the
	Conventional Commits breaking-change convention, then push another commit:
	  - title: add a '!' before the colon, e.g. 'feat(clearing)!: change the settlement API'
	  - body:  add a footer line, e.g. 'BREAKING CHANGE: the settlement API is now incompatible'
	Once BOTH markers are present, this check no longer requires compatibility for the PR.
	EOF
  } >&2
  exit 1
fi

echo "All candid interfaces are backward-compatible."
