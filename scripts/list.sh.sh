#!/usr/bin/env bash
set -euo pipefail

# Prints the shell scripts of the repository, one per line: a .sh extension or a Bourne shebang.
# With --modified, only those changed since the last commit, staged or not.

cd "$(dirname "$(realpath "$0")")/.." || exit

case "${1:-}" in
--modified) list=(git diff --name-only --diff-filter=d HEAD) ;;
*) list=(git ls-files) ;;
esac

"${list[@]}" | while read -r line; do
  if [[ "$line" = *.sh ]] || file "$line" | grep -qw Bourne; then echo "$line"; fi
done
