#!/usr/bin/env bash
# GitHub's Linux runners build the same test targets for both runtime backends.
set -euo pipefail

llvm="$(rustc "+$2" --print target-libdir)/../bin"
target=target/llvm-cov-target
evidence=target/evidence

pack() {
    local backend=${HTLK_TEST_BACKEND:?} binary
    mkdir -p "$evidence"
    "$llvm/llvm-profdata" merge -sparse "$target"/*.profraw -o "$evidence/$backend.profdata"

    # Stable uses deps/; the pinned nightly uses build/<crate>/<hash>/out/.
    # Keep test and example executables, not build scripts or native build tools.
    cd "$target"
    find debug -type f -perm -111 ! -name '*.*' \
        \( -path 'debug/deps/*' -o -path 'debug/examples/*' \
           -o -path 'debug/build/*/*/out/*-????????????????' \) |
        LC_ALL=C sort > "../evidence/$backend.targets"
    test -s "../evidence/$backend.targets"
    if [[ $backend == sqlite ]]; then
        # Keep the executable names but place maps outside debug/build, which
        # cargo-llvm-cov skips without Cargo's corresponding fingerprint files.
        mkdir -p maps/debug/deps
        while read -r binary; do
            "$llvm/llvm-objcopy" --strip-all --only-section=__llvm_covmap \
                --only-section=__llvm_covfun --only-section=__llvm_prf_names \
                "$binary" "maps/debug/deps/${binary##*/}"
        done < ../evidence/sqlite.targets
        tar -C maps -czf ../evidence/maps.tar.gz debug
    fi
}

merge() {
    diff -u "$evidence/sqlite.targets" "$evidence/postgres.targets"
    mkdir -p "$target"
    tar -C "$target" -xzf "$evidence/maps.tar.gz"
    # With no raw files, cargo-llvm-cov 0.9.1 reads <workspace directory>.profdata.
    "$llvm/llvm-profdata" merge -sparse "$evidence"/{sqlite,postgres}.profdata \
        -o "$target/${PWD##*/}.profdata"
}

case $1 in
    pack) pack ;;
    merge) merge ;;
    *) exit 2 ;;
esac
