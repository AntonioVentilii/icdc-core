#!/bin/bash
set -euo pipefail

# Runs the integration tests. With `--shard N/M` it runs only the Nth of M
# slices, so CI can spread the suite over M parallel jobs: the tests are
# listed, sorted by name and dealt out in turn, so every test lands in exactly
# one slice, a new one included, and the slow modules spread over all of them.
# A slice still runs in one process, so each fixture is deployed once per
# slice (see `TestSetup` in src/clearing/tests/it/utils/test_environment.rs).

export RUST_BACKTRACE=1
export RUSTFLAGS="-D warnings"

if [[ $# -eq 0 ]]; then
  cargo test --test it
  exit 0
fi

usage() {
  echo "Usage: $0 [--shard N/M]" >&2
  exit 1
}

[[ $# -eq 2 && $1 == "--shard" && $2 =~ ^([1-9][0-9]*)/([1-9][0-9]*)$ ]] || usage
shard=${BASH_REMATCH[1]}
shards=${BASH_REMATCH[2]}
((shard <= shards)) || usage

slice=()
index=0
while IFS= read -r test_name; do
  if ((index % shards == shard - 1)); then
    slice+=("$test_name")
  fi
  index=$((index + 1))
done < <(cargo test --test it -- --list --format terse | sed -n 's/: test$//p' | sort)

if [[ ${#slice[@]} -eq 0 ]]; then
  echo "Shard $shard/$shards has no tests: there are only $index." >&2
  exit 1
fi

# A slice that silently selected fewer tests would pass while skipping them, so
# check that the filters select exactly the slice before running it.
selected=$(cargo test --test it -- --list --format terse --exact "${slice[@]}" | grep -c ': test$' || true)
if [[ $selected -ne ${#slice[@]} ]]; then
  echo "Shard $shard/$shards selects $selected tests instead of ${#slice[@]}." >&2
  exit 1
fi

echo "Shard $shard/$shards: ${#slice[@]} of $index tests."
cargo test --test it -- --exact "${slice[@]}"
