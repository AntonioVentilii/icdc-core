#!/usr/bin/env bash
set -euo pipefail

# Prints the shell scripts of the repository, one per line: a .sh extension or a Bourne shebang.
# With --modified, only those changed since the last commit.

cd "$(dirname "$(realpath "$0")")/.." || exit

git ls-files "$@" | while read -r line; do
  if [[ "$line" = *.sh ]] || file "$line" | grep -qw Bourne; then echo "$line"; fi
done
