#!/usr/bin/env bash
# Compare both locked graphs. Re-resolving a historical manifest can fail when
# the fix under review replaces an exact dependency that has since been yanked.
set -euo pipefail
base=$(git rev-parse --verify "${1:?expected base revision}^{commit}")
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
git archive "$base" | tar -x -C "$scratch"

packages=$(cargo metadata --manifest-path "$scratch/Cargo.toml" --no-deps --locked \
  --format-version 1 | jq -er '.packages[].name')
for package in $packages; do
  for tree in "$scratch" "$PWD"; do
    cargo +nightly-2026-10-20 rustdoc --manifest-path "$tree/Cargo.toml" \
      --target-dir "$tree/target/compatibility" --locked --all-features \
      -p "$package" --lib -- -Z unstable-options --output-format json
  done
  file="target/compatibility/doc/${package//-/_}.json"
  cargo semver-checks --baseline-rustdoc "$scratch/$file" --current-rustdoc "$file"
done
