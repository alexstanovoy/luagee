#!/usr/bin/env bash
# Downloads pinned, SHA-256-verified upstream Aergo smart-contract Lua test scripts into
# gitignored temp/suites/aergo/ (aergoio/aergo is MIT; kept out of Cargo crates for clean packaging).
#
#   tools/suites/fetch_aergo.sh
#
# Prints the fetched root directory on stdout. Refuses any file whose SHA-256 differs from its pin.
set -euo pipefail
here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd -P)
suites=$here/temp/suites

# aergoio/aergo (MIT), develop @ 2026-10-20
aergo_commit=5d2e6c8f07ae3ff8ad6f29b9ba7dde9261fd431b
aergo_base=https://raw.githubusercontent.com/aergoio/aergo/$aergo_commit
aergo_dir=$suites/aergo

# Format: "<sha256> <relative-path>"
entries=(
    "3e791aa2c0ae2489fbab3e41b578e3d6c9a2cdaa5e304370af81659e3aa89cea contract/vm_dummy/test_files/type_utf.lua"
    "8427d6de3b275650445968743aeb4b77e983a8fee90a9d0161c6bf78b6fa1115 contract/vm_dummy/test_files/kvstore.lua"
    "c5e1066f54e5ae9b1c2340c6a13c46e899efb07f489bb0f0d58314b78a974ffb contract/vm_dummy/test_files/all_types.lua"
    "e5c0517d0addb21a05aa7a9bb88ed9099d3549d48339122cba866c3211b034a7 contract/vm_dummy/test_files/type_array.lua"
    "848154a9860801bcf969cc3b15df6546cfa941515f2dc4a0c621d015f083f005 contract/vm_dummy/test_files/type_dynamicarray.lua"
    "0712e69789fea40db2efc7fa802d781d00d56e387af8b4fb59d12c5092d4ae54 contract/vm_dummy/test_files/type_multiarray_1.lua"
    "21800ca640e08c581ae901ce306c01ecbede7dc98dc79cba23c9d7a74b54fd93 contract/vm_dummy/test_files/type_mapkey.lua"
    "1532f004963729facb11478988856c4a88c60aa4764fee88998d657abe0f3f48 contract/vm_dummy/test_files/type_statevarfieldupdate.lua"
    "a889603db48c695eff87bfa04824f62a8ace9fa9b6035b87ce066e5529d7eca0 contract/vm_dummy/test_files/contract_system.lua"
    "e0dea451a6fd1c92bc700d9af6d7472dbb835229610871f4cda9d73499f198cb contract/vm_dummy/test_files/contract_hello.lua"
    "a58d7136137017fb7533141e882a443b98664939239e7bba0e5c83c1607a76cd contract/vm_dummy/test_files/event.lua"
    "b1d537c8048aa8c76ed0567123a7354db5e31d079b50074e7b869a8bfc9aaaba contract/vm_dummy/test_files/feature_pcall_nested.lua"
    "65a3773ed8e6eda1971223250e3758ca39aa12b26a3a661e5484c33b4eb75375 contract/vm_dummy/test_files/disabled-functions.lua"
    "7310ab2b9b1219e0891e27f775b7a7a08c629680c76259d745481d1b943d8383 contract/vm_dummy/test_files/infiniteloop.lua"
    "7f5524e4837df8c45b35df532317cae28296daddb78d2fb3c9fead66a3c39e01 contract/vm_dummy/test_files/gas_op.lua"
    "ca3ba2401b972f4c8f8a926e94e05f11bdb8f641c46c2d8ec8a100d084ec7e2c contract/vm_dummy/test_files/gas_bf_v4.lua"
)

verify_existing() {
    local entry sha rel
    for entry in "${entries[@]}"; do
        sha=${entry%% *}
        rel=${entry#* }
        [ -f "$aergo_dir/$rel" ] || return 1
        echo "$sha  $aergo_dir/$rel" | sha256sum --check --quiet --status || return 1
    done
    return 0
}

if ! verify_existing; then
    mkdir -p "$suites"
    fresh=$(mktemp -d "$suites/aergo.XXXXXX")
    trap 'rm -rf -- "${fresh:-}"' EXIT
    for entry in "${entries[@]}"; do
        sha=${entry%% *}
        rel=${entry#* }
        mkdir -p "$fresh/$(dirname -- "$rel")"
        curl --fail --silent --show-error --location --proto '=https' --user-agent 'Mozilla/5.0' \
            --output "$fresh/$rel" "$aergo_base/$rel" >&2
        if ! echo "$sha  $fresh/$rel" | sha256sum --check --quiet --status; then
            echo "fetch_aergo.sh: $aergo_base/$rel does not match pinned sha256 $sha; refusing it" >&2
            exit 1
        fi
    done
    rm -rf -- "$aergo_dir"
    mv -T -- "$fresh" "$aergo_dir"
    trap - EXIT
fi

echo "$aergo_dir"
