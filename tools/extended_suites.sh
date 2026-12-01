#!/usr/bin/env bash
# Extended external test suites (kept outside the offline `cargo test` merge gate because they download
# large or non-MIT external corpora into gitignored `temp/suites/`).
#
#   tools/extended_suites.sh            run all extended suites (currently: factorio)
#   tools/extended_suites.sh factorio   run the Factorio data-stage suite (131K+ LOC) and verify 4 hard invariants:
#                                         1. Hash-key independence (Keys::hash A vs B -> bit-identical pairs() SHA-256 & fuel)
#                                         2. Cross-platform WASM determinism (native x86-64 vs wasm32-wasip1 under wasmtime)
#                                         3. GC determinism (GcStress::Off vs GcStress::Incremental -> bit-identical SHA-256)
#                                         4. Reference Lua equivalence (sorted data.raw SHA-256 & counts vs LuaJIT -joff)
set -euo pipefail
here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)
cd "$here"

extract_field() { # line key
    local line=$1 key=$2
    printf '%s\n' "$line" | tr ' ' '\n' | sed -n "s/^${key}=//p" | head -n 1
}

run_factorio() {
    echo "== fetch factorio-data + serpent (pinned sha256)"
    local fetch_out
    fetch_out=$(tools/suites/fetch_factorio.sh)
    mapfile -t paths <<< "$fetch_out"
    local factorio_dir=${paths[0]}
    local serpent_file=${paths[1]}

    echo "== build native factorio_suite (test-release)"
    cargo build --locked --profile test-release -p luagee --example factorio_suite
    local native_bin=${CARGO_TARGET_DIR:-target}/test-release/examples/factorio_suite

    echo "== native: hash-key independence (seed A vs seed B) + GcStress::Incremental"
    local native_out
    native_out=$("$native_bin" --verify-all "$factorio_dir" "$serpent_file")
    printf '%s\n' "$native_out"

    local seed_a_line seed_b_line gc_line
    seed_a_line=$(printf '%s\n' "$native_out" | grep '^native-seed-A:')
    seed_b_line=$(printf '%s\n' "$native_out" | grep '^native-seed-B:')
    gc_line=$(printf '%s\n' "$native_out" | grep '^native-gc-stress-inc:')

    local native_raw_sha native_sorted_sha native_cats native_protos native_fuel
    native_raw_sha=$(extract_field "$seed_a_line" raw_pairs_sha256)
    native_sorted_sha=$(extract_field "$seed_a_line" sorted_sha256)
    native_cats=$(extract_field "$seed_a_line" categories)
    native_protos=$(extract_field "$seed_a_line" prototypes)
    native_fuel=$(extract_field "$seed_a_line" fuel)

    local seed_b_sha gc_sha
    seed_b_sha=$(extract_field "$seed_b_line" raw_pairs_sha256)
    gc_sha=$(extract_field "$gc_line" raw_pairs_sha256)
    [ "$native_raw_sha" = "$seed_b_sha" ] || { echo "FAIL: hash-key A != B"; exit 1; }
    [ "$native_raw_sha" = "$gc_sha" ] || { echo "FAIL: GcStress::Off != GcStress::Incremental"; exit 1; }

    echo "== wasm32-wasip1: build & run factorio_suite under pinned wasmtime"
    local target=wasm32-wasip1
    rustup target list --installed | grep -qx "$target" || rustup target add "$target"
    # Ensure pinned wasmtime is downloaded into temp/wasm-tools using tools/wasm.sh.
    local wasmtime_bin=$here/temp/wasm-tools/v50.0.1/wasmtime-v50.0.1-x86_64-linux/wasmtime
    if [ ! -x "$wasmtime_bin" ]; then
        tools/wasm.sh deterministic >/dev/null
    fi
    cargo rustc --locked --profile test-release -p luagee --example factorio_suite --target "$target" -- \
        -C link-arg=-zstack-size=$((512 << 10))
    local wasm_bin=${CARGO_TARGET_DIR:-target}/$target/test-release/examples/factorio_suite.wasm
    local wasm_out
    wasm_out=$("$wasmtime_bin" run -W max-wasm-stack=$((448 << 10)) -W timeout=600s \
        --dir "$here/temp/suites::/suites" \
        "$wasm_bin" /suites/factorio-data /suites/serpent/serpent.lua)
    printf '%s\n' "$wasm_out"

    local wasm_raw_sha wasm_sorted_sha wasm_fuel wasm_cats wasm_protos
    wasm_raw_sha=$(extract_field "$wasm_out" raw_pairs_sha256)
    wasm_sorted_sha=$(extract_field "$wasm_out" sorted_sha256)
    wasm_fuel=$(extract_field "$wasm_out" fuel)
    wasm_cats=$(extract_field "$wasm_out" categories)
    wasm_protos=$(extract_field "$wasm_out" prototypes)
    if [ "$native_raw_sha" != "$wasm_raw_sha" ]; then
        echo "FAIL: native raw_pairs_sha256 ($native_raw_sha) != wasm32-wasip1 ($wasm_raw_sha)" >&2
        exit 1
    fi
    if [ "$native_sorted_sha" != "$wasm_sorted_sha" ]; then
        echo "FAIL: native sorted_sha256 ($native_sorted_sha) != wasm32-wasip1 ($wasm_sorted_sha)" >&2
        exit 1
    fi
    if [ "$native_fuel" != "$wasm_fuel" ]; then
        echo "FAIL: native fuel ($native_fuel) != wasm32-wasip1 ($wasm_fuel)" >&2
        exit 1
    fi
    if [ "$native_cats" != "$wasm_cats" ] || [ "$native_protos" != "$wasm_protos" ]; then
        echo "FAIL: native counts ($native_cats/$native_protos) != wasm32-wasip1 ($wasm_cats/$wasm_protos)" >&2
        exit 1
    fi

    echo "== reference LuaJIT (-joff): verify sorted data.raw SHA-256 and counts"
    local ref_out
    ref_out=$(tools/ref/build.sh)
    mapfile -t refs <<< "$ref_out"
    local luajit_bin=${refs[0]}
    local ref_meta_file
    ref_meta_file=$(mktemp)
    trap 'rm -f -- "${ref_meta_file:-}"' RETURN
    local ref_sorted_sha
    ref_sorted_sha=$("$luajit_bin" -joff tools/suites/factorio_ref.lua "$factorio_dir" "$serpent_file" \
        2>"$ref_meta_file" | sha256sum | awk '{print $1}')
    local ref_meta
    ref_meta=$(cat "$ref_meta_file")
    echo "ref-luajit-joff: sorted_sha256=$ref_sorted_sha $ref_meta"

    local ref_cats ref_protos
    ref_cats=$(extract_field "$ref_meta" categories)
    ref_protos=$(extract_field "$ref_meta" prototypes)

    if [ "$native_cats" != "$ref_cats" ] || [ "$native_protos" != "$ref_protos" ]; then
        echo "FAIL: prototype counts mismatch: luagee ($native_cats/$native_protos) != ref LuaJIT ($ref_cats/$ref_protos)" >&2
        exit 1
    fi
    if [ "$native_sorted_sha" != "$ref_sorted_sha" ]; then
        echo "FAIL: sorted_sha256 mismatch: luagee ($native_sorted_sha) != ref LuaJIT ($ref_sorted_sha)" >&2
        exit 1
    fi

    echo "FACTORIO-SUITE-OK (raw_pairs_sha256=$native_raw_sha sorted_sha256=$native_sorted_sha categories=$native_cats prototypes=$native_protos)"
}

case "${1:-all}" in
all|factorio)
    run_factorio
    ;;
*)
    sed -n '2,12p' "$0"
    exit 2
    ;;
esac
