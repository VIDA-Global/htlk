#!/usr/bin/env bash
# Keep local, PR, and release validation on the same feature matrix.
set -euo pipefail

check() {
    cargo check --workspace --locked "$@"
    cargo clippy --workspace --locked "$@" -- -D warnings
}

format() {
    cargo fmt --all -- --check
    local spacing=tools/item-spacing/Cargo.toml
    cargo fmt --manifest-path "$spacing" -- --check
    cargo test --locked --manifest-path "$spacing"
    cargo run --locked --manifest-path "$spacing"
}

lint() {
    check --all-targets --all-features
    check --all-targets --no-default-features --features sqlite
    check --all-targets --no-default-features --features postgres
    # Without a backend, only the library embedding surface is supported.
    check --lib --no-default-features
}

case ${1:-all} in
    format) format ;;
    lint) lint ;;
    all) format; lint ;;
    *) echo "Usage: $0 [format|lint|all]" >&2; exit 2 ;;
esac
