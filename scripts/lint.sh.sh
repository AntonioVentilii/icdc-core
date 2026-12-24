#!/usr/bin/env bash

set -euo pipefail

cd "$(dirname "$(realpath "$0")")/.." || exit

print_help() {
  cat <<-EOF

	Lints bash scripts
	EOF
}

options=(-e SC1090 -e SC1091)

case "${1:-}" in
--help) print_help && exit 0 ;;
"") scripts/list.sh.sh | xargs -P8 -I{} shellcheck "${options[@]}" "{}" ;;
esac
