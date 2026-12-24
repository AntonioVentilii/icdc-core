#!/usr/bin/env bash
cd "$(dirname "$(realpath "$0")")/.." || exit

print_help() {
  cat <<-EOF

	Formats bash scripts.
	EOF
  # TODO: Consider using clap for argument parsing.  If not, describe the flags here.
}

# Formatting options
options=(-i 2)

case "${1:-}" in
--help) print_help && exit 0 ;;
--list | -l) scripts/list.sh.sh ;;
--check | -c) scripts/list.sh.sh | xargs -P8 -I{} shfmt "${options[@]}" -d "{}" ;;
--modified | -m) scripts/list.sh.sh --modified | xargs -P8 -I{} shfmt -l -w "${options[@]}" "{}" ;;
"") scripts/list.sh.sh | xargs -P8 -I{} shfmt -l -w "${options[@]}" "{}" ;;
--)
  shift 1
  for file in "$@"; do shfmt -l -w "${options[@]}" "$file"; done
  ;;
*) for file in "$@"; do shfmt -l -w "${options[@]}" "$file"; done ;;
esac
