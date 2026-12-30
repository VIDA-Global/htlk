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

    # Preserve the executable names cargo-llvm-cov uses to select workspace targets.
    cd "$target"
    find debug/deps debug/examples -type f -perm -111 ! -name '*.*' |
        LC_ALL=C sort > "../evidence/$backend.targets"
    test -s "../evidence/$backend.targets"
    if [[ $backend == sqlite ]]; then
        # llvm-cov only reads coverage maps and profile names from the ELF files.
        mkdir -p maps/debug/{deps,examples}
        while read -r binary; do
            "$llvm/llvm-objcopy" --strip-all --only-section=__llvm_covmap \
                --only-section=__llvm_covfun --only-section=__llvm_prf_names \
                "$binary" "maps/$binary"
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
