#!/usr/bin/env bash
# Run from the workspace root with the quality Python environment active.
set -euo pipefail

policy() {
  node tools/quality/policy.mjs "$base"
  node --test tools/quality/*.test.mjs
  python -m unittest discover tools/quality
  python -m unittest discover tools
  python tools/quality/repository.py "$base"
  git ls-files -z '*.py' | xargs -0 ruff check
  git ls-files -z '*.sh' | xargs -0 shellcheck
  git ls-files -z '*.mjs' | xargs -0 -n1 node --check
  python tools/quality/structure.py --working-tree --complexity "$scratch/complexity.json"
  node tools/quality/history.mjs "$scratch/complexity.json"
}

check() {
  policy
  actionlint
  node tools/validate-docs.mjs
  node specs/validate-specs.mjs
  node tools/validate-executable-fixtures.mjs
  node --test tools/*.test.mjs
  bash tools/check-rust.sh
  RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps --locked
  cargo deny check
  cargo machete
  cargo about generate about.hbs --workspace --all-features --locked --fail --output-file "$scratch/notices"
  diff -u THIRD_PARTY_LICENSES "$scratch/notices"
  bash tools/quality/compatibility.sh "$base"
}

tests() {
  : "${HTLK_TEST_POSTGRES_URL:?set a disposable PostgreSQL URL}"
  cargo test --workspace --all-features --locked
  cargo test --workspace --no-default-features --features sqlite --lib --examples --locked
}

coverage() {
  : "${HTLK_TEST_POSTGRES_URL:?set a disposable PostgreSQL URL}"
  local tool thresholds
  local flags=()
  for tool in +1.98.0 +nightly-2026-10-20; do
    thresholds=tools/coverage-thresholds.json
    if [[ $tool == +nightly* ]]; then
      thresholds=tools/coverage-branch-thresholds.json
      flags=(--branch)
    fi
    cargo "$tool" llvm-cov clean --workspace
    for backend in sqlite postgres; do
      HTLK_TEST_BACKEND=$backend cargo "$tool" llvm-cov --workspace --all-features --all-targets \
        --locked ${flags[@]+"${flags[@]}"} --no-report
    done
    cargo "$tool" llvm-cov report --workspace --json --output-path "$scratch/$tool.json"
    node tools/coverage.mjs "$scratch/$tool.json" --check "$thresholds"
    if [[ $tool == +1.98.0 ]]; then
      cargo "$tool" llvm-cov report --workspace --no-default-ignore-filename-regex --lcov --output-path "$scratch/lcov"
      node tools/quality/patch.mjs "$base" "$scratch/lcov"
    fi
  done
}

mutation() {
  git diff --no-color "$base" HEAD -- 'crates/*/src/*.rs' 'src/*.rs' > "$scratch/patch"
  node tools/quality/mutation.mjs "$scratch/patch"
}

case ${1:-} in
  fmt)
    cargo fmt --all
    cargo fmt --manifest-path tools/item-spacing/Cargo.toml
    exec cargo run --locked --manifest-path tools/item-spacing/Cargo.toml -- --write ;;
  test) tests; exit ;;
  policy|quick|check|coverage|mutation|all) ;;
  *) echo "Usage: bash tools/quality.sh {fmt|policy|quick|check|test|coverage|mutation|all} [base]" >&2; exit 2 ;;
esac
base=$(git rev-parse --verify --end-of-options "${2:-HEAD^}^{commit}")
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
case $1 in
  policy) policy ;;
  quick)
    cargo fmt --all -- --check
    cargo fmt --manifest-path tools/item-spacing/Cargo.toml -- --check
    cargo run --locked --manifest-path tools/item-spacing/Cargo.toml
    policy ;;
  check) check ;;
  coverage|mutation|all)
    if [[ -n $(git status --porcelain) ]]; then
      echo "Commit the candidate first: differential analysis compares the base to HEAD." >&2
      exit 1
    fi
    if [[ $1 == all ]]; then
      check
      tests
      coverage
      mutation
      cargo package --workspace --all-features --locked --target-dir "$scratch/packages"
    else
      "$1"
    fi ;;
esac
