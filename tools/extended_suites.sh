#!/usr/bin/env bash
# Extended external test suites (kept outside the offline `cargo test` merge gate because they download
# large or non-MIT external corpora into gitignored `temp/suites/`).
#
#   tools/extended_suites.sh            run all 15 extended suites
#   tools/extended_suites.sh all        same as above
#   tools/extended_suites.sh factorio   run the Factorio data-stage suite (131K+ LOC) and verify 4 hard invariants:
#                                         1. Hash-key independence (Keys::hash A vs B -> bit-identical pairs() SHA-256 & fuel)
#                                         2. Cross-platform WASM determinism (native x86-64 vs wasm32-wasip1 under wasmtime)
#                                         3. GC determinism (GcStress::Off vs GcStress::Incremental -> bit-identical SHA-256)
#                                         4. Reference Lua equivalence (sorted data.raw SHA-256 & counts vs LuaJIT -joff)
#   tools/extended_suites.sh faf        run the SupCom FAF core Lua suite (FAForever/fa) and verify 4 hard invariants + golden SHA-256 pins
#   tools/extended_suites.sh kividb     run the kividb Lua scripting & parallel-scripts suite over luagee_mlua + Send + golden SHA-256 pins
#   tools/extended_suites.sh capi       run all 5 C-API external suites (openra, aergo, luanti, recoil, mpv)
#   tools/extended_suites.sh openra     run OpenRA campaign/mission C-API suite (GPL-3.0 fetched, pinned SHA-256)
#   tools/extended_suites.sh aergo      run Aergo smart-contract C-API suite (MIT fetched, utf8 + fuel + __gc)
#   tools/extended_suites.sh luanti     run Luanti builtin/common busted C-API suite (LGPL-2.1 fetched, 137 specs)
#   tools/extended_suites.sh recoil     run RecoilEngine (SpringRTS) C-API suite (GPL-2.0 fetched, newproxy+__gc)
#   tools/extended_suites.sh mpv        run mpv assdraw and options through the C API
#   tools/extended_suites.sh SUITE      run one Wave-2 Lua suite (libdeflate, fennel, mlcache, jumper,
#                                      teal, inspect, awesome) across seeds, GC modes, WASI and references
set -euo pipefail
here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)
cd "$here"

CLEANUP_FILES=()
cleanup_tmp() {
    local f
    for f in "${CLEANUP_FILES[@]+"${CLEANUP_FILES[@]}"}"; do
        [ -n "$f" ] && rm -rf -- "$f"
    done
}
trap cleanup_tmp EXIT

extract_field() { # line key
    local line=$1 key=$2
    printf '%s\n' "$line" | tr ' ' '\n' | sed -n "s/^${key}=//p" | head -n 1
}

assert_eq() { # label actual expected
    if [ "$2" != "$3" ]; then
        echo "FAIL: $1 mismatch: got '$2', expected '$3'" >&2
        exit 1
    fi
}

capi_built=0
capi_libdir=
ref_built=0
ref_luajit_dir=
ref_lua51_dir=

ensure_capi_built() {
    if [ "$capi_built" = 1 ]; then
        return 0
    fi
    echo "== build luagee_capi (release cdylib + staticlib)"
    cargo build --locked --release -p luagee_capi
    local target_dir=${CARGO_TARGET_DIR:-$here/target}
    capi_libdir="$target_dir/release"
    [ -f "$capi_libdir/libluagee_capi.so" ] || { echo "missing $capi_libdir/libluagee_capi.so" >&2; exit 1; }
    [ -f "$capi_libdir/libluagee_capi.a" ]  || { echo "missing $capi_libdir/libluagee_capi.a" >&2; exit 1; }
    capi_built=1
}

ensure_ref_built() {
    if [ "$ref_built" = 1 ]; then
        return 0
    fi
    echo "== build reference interpreters (LuaJIT 2.1 + PUC Lua 5.1.5)"
    tools/ref/build.sh >/dev/null
    ref_luajit_dir="$here/temp/ref/luajit/src"
    ref_lua51_dir="$here/temp/ref/lua-5.1.5/src"
    [ -f "$ref_luajit_dir/libluajit.a" ] || { echo "missing $ref_luajit_dir/libluajit.a" >&2; exit 1; }
    [ -f "$ref_lua51_dir/liblua.a" ]     || { echo "missing $ref_lua51_dir/liblua.a" >&2; exit 1; }
    ref_built=1
}

stage_wave2() {
    local name=$1 stage=$2
    echo "== [$name] stage pinned upstream Lua fixtures (SHA-256 verified)"
    python3 -I tools/suites/wave2.py stage "$name" "$stage" --fetch
}

# Compile & run a C11 C-API harness under GCC (.so + .a), Clang (.so + .a), ref LuaJIT (-joff),
# and optionally ref PUC Lua 5.1.5, verifying pinned golden SHA-256, exact fuel, and __gc counts.
run_capi_suite_generic() {
    local suite_name=$1
    local banner=$2
    local fetch_script=$3
    local harness_src=$4
    local check_lua51=$5      # 1 or 0
    local sha_key=$6          # e.g. sha256 or common_sha256
    local full_sha_key=$7     # e.g. "" or full_sha256
    local fuel_key=$8         # e.g. fuel or full_fuel
    local pin_sha=$9
    local pin_full_sha=${10}
    local pin_fuel=${11}
    local pin_gc=${12}
    local pin_memory=${13:-} pin_stress_fuel=${14:-} pin_stress_memory=${15:-}
    local cflags=(-std=c11 -O2 -Wall -Wextra -Werror)
    if [ "$suite_name" = mpv ]; then
        cflags+=(-DNDEBUG)
    fi

    ensure_capi_built
    ensure_ref_built

    local suite_dir
    if [ -n "$fetch_script" ]; then
        echo "== [$suite_name] fetch pinned upstream Lua corpus (SHA-256 verified)"
        local fetched_dir
        fetched_dir=$("$fetch_script")
        suite_dir="temp/suites/$suite_name"
        assert_eq "$suite_name fetched path" "$fetched_dir" "$here/$suite_dir"
    else
        mkdir -p temp/suites/wave2
        suite_dir=$(mktemp -d "temp/suites/wave2/.${suite_name}.XXXXXX")
        CLEANUP_FILES+=("$suite_dir")
        stage_wave2 "$suite_name" "$suite_dir"
    fi

    local tmpdir
    tmpdir=$(mktemp -d "${TMPDIR:-/tmp}/luagee-suite-${suite_name}.XXXXXX")
    CLEANUP_FILES+=("$tmpdir")

    local inc="$here/crates/luagee_capi/include"
    local suites_inc="$here/tools/suites"

    for compiler in gcc clang; do
        command -v "$compiler" >/dev/null 2>&1 || {
            echo "FAIL: required C compiler '$compiler' not found in PATH" >&2
            exit 1
        }
        for link_kind in so a; do
            local bin="$tmpdir/${suite_name}_${compiler}_${link_kind}"
            if [ "$link_kind" = "so" ]; then
                "$compiler" "${cflags[@]}" -DHARNESS_LUAGEE=1 \
                    -I"$inc" -I"$suites_inc" "$harness_src" \
                    -L"$capi_libdir" -Wl,-rpath,"$capi_libdir" -lluagee_capi -lm \
                    -o "$bin"
            else
                "$compiler" "${cflags[@]}" -DHARNESS_LUAGEE=1 \
                    -I"$inc" -I"$suites_inc" "$harness_src" \
                    "$capi_libdir/libluagee_capi.a" -lpthread -ldl -lm \
                    -o "$bin"
            fi
            echo "== [$suite_name] run luagee_capi ($compiler .$link_kind)"
            local out
            out=$("$bin" "$suite_dir")
            printf '%s\n' "$out"

            local line_a line_b line_gc
            line_a=$(printf '%s\n' "$out" | grep '^seed-A:')
            line_b=$(printf '%s\n' "$out" | grep '^seed-B:')
            line_gc=$(printf '%s\n' "$out" | grep '^gc-stress:')

            local sha_a sha_b sha_gc fuel_a fuel_b gc_a gc_b gc_gc
            sha_a=$(extract_field "$line_a" "$sha_key")
            sha_b=$(extract_field "$line_b" "$sha_key")
            sha_gc=$(extract_field "$line_gc" "$sha_key")
            fuel_a=$(extract_field "$line_a" "$fuel_key")
            fuel_b=$(extract_field "$line_b" "$fuel_key")
            gc_a=$(extract_field "$line_a" udata_gc)
            gc_b=$(extract_field "$line_b" udata_gc)
            gc_gc=$(extract_field "$line_gc" udata_gc)

            assert_eq "$suite_name/$compiler.$link_kind seed-A $sha_key" "$sha_a" "$pin_sha"
            assert_eq "$suite_name/$compiler.$link_kind seed-B $sha_key" "$sha_b" "$pin_sha"
            assert_eq "$suite_name/$compiler.$link_kind gc-stress $sha_key" "$sha_gc" "$pin_sha"
            assert_eq "$suite_name/$compiler.$link_kind seed-A $fuel_key" "$fuel_a" "$pin_fuel"
            assert_eq "$suite_name/$compiler.$link_kind seed-B $fuel_key" "$fuel_b" "$pin_fuel"
            assert_eq "$suite_name/$compiler.$link_kind seed-A udata_gc" "$gc_a" "$pin_gc"
            assert_eq "$suite_name/$compiler.$link_kind seed-B udata_gc" "$gc_b" "$pin_gc"
            assert_eq "$suite_name/$compiler.$link_kind gc-stress udata_gc" "$gc_gc" "$pin_gc"

            if [ -n "$pin_memory" ]; then
                assert_eq "$suite_name/$compiler.$link_kind seed-A memory" "$(extract_field "$line_a" memory)" "$pin_memory"
                assert_eq "$suite_name/$compiler.$link_kind seed-B memory" "$(extract_field "$line_b" memory)" "$pin_memory"
                assert_eq "$suite_name/$compiler.$link_kind gc-stress memory" "$(extract_field "$line_gc" memory)" "$pin_stress_memory"
                assert_eq "$suite_name/$compiler.$link_kind gc-stress $fuel_key" "$(extract_field "$line_gc" "$fuel_key")" "$pin_stress_fuel"
            fi

            if [ -n "$full_sha_key" ]; then
                local f_a f_b f_gc
                f_a=$(extract_field "$line_a" "$full_sha_key")
                f_b=$(extract_field "$line_b" "$full_sha_key")
                f_gc=$(extract_field "$line_gc" "$full_sha_key")
                assert_eq "$suite_name/$compiler.$link_kind seed-A $full_sha_key" "$f_a" "$pin_full_sha"
                assert_eq "$suite_name/$compiler.$link_kind seed-B $full_sha_key" "$f_b" "$pin_full_sha"
                assert_eq "$suite_name/$compiler.$link_kind gc-stress $full_sha_key" "$f_gc" "$pin_full_sha"
            fi
        done
    done

    # Cross-check against reference LuaJIT 2.1 (-joff) linked to the exact same C harness!
    local ref_lj_bin="$tmpdir/${suite_name}_ref_luajit"
    gcc "${cflags[@]}" -DHARNESS_REF_LUAJIT=1 \
        -I"$ref_luajit_dir" -I"$suites_inc" "$harness_src" \
        "$ref_luajit_dir/libluajit.a" -ldl -lm \
        -o "$ref_lj_bin"
    echo "== [$suite_name] run reference LuaJIT 2.1 (-joff)"
    local ref_lj_out ref_lj_sha
    ref_lj_out=$("$ref_lj_bin" "$suite_dir")
    printf '%s\n' "$ref_lj_out"
    ref_lj_sha=$(extract_field "$ref_lj_out" "$sha_key")
    assert_eq "$suite_name/ref-luajit-joff $sha_key" "$ref_lj_sha" "$pin_sha"

    # Cross-check against reference PUC Lua 5.1.5 when suite does not require LuaJIT bit lib
    if [ "$check_lua51" = "1" ]; then
        local ref_51_bin="$tmpdir/${suite_name}_ref_lua51"
        gcc "${cflags[@]}" -DHARNESS_REF_LUA51=1 \
            -I"$ref_lua51_dir" -I"$suites_inc" "$harness_src" \
            "$ref_lua51_dir/liblua.a" -ldl -lm \
            -o "$ref_51_bin"
        echo "== [$suite_name] run reference PUC Lua 5.1.5"
        local ref_51_out ref_51_sha
        ref_51_out=$("$ref_51_bin" "$suite_dir")
        printf '%s\n' "$ref_51_out"
        ref_51_sha=$(extract_field "$ref_51_out" "$sha_key")
        assert_eq "$suite_name/ref-lua51 $sha_key" "$ref_51_sha" "$pin_sha"
    fi

    rm -rf -- "$tmpdir"
    if [ -n "$full_sha_key" ]; then
        echo "$banner ($sha_key=$pin_sha $full_sha_key=$pin_full_sha $fuel_key=$pin_fuel udata_gc=$pin_gc compilers=gcc+clang link=so+a)"
    else
        echo "$banner ($sha_key=$pin_sha $fuel_key=$pin_fuel udata_gc=$pin_gc compilers=gcc+clang link=so+a)"
    fi
}

run_openra() {
    run_capi_suite_generic \
        openra \
        OPENRA-SUITE-OK \
        tools/suites/fetch_openra.sh \
        tools/suites/openra_capi_harness.c \
        1 \
        sha256 "" fuel \
        2e922667f3b548b5e0202806cce437cdac5ee2dcdc62f1e242a32ecf82908082 \
        "" \
        369755 \
        597
}

run_aergo() {
    run_capi_suite_generic \
        aergo \
        AERGO-SUITE-OK \
        tools/suites/fetch_aergo.sh \
        tools/suites/aergo_capi_harness.c \
        0 \
        common_sha256 full_sha256 full_fuel \
        14cd0766e97ce337758c6b8293729a4823f656cd2e0ae2821a8606108bd041b0 \
        744e30d6143a9b5d0dd8dc58dab2afef0c94b540af69a039890fc14b04f874be \
        20399737 \
        45
}

run_luanti() {
    run_capi_suite_generic \
        luanti \
        LUANTI-SUITE-OK \
        tools/suites/fetch_luanti.sh \
        tools/suites/luanti_capi_harness.c \
        1 \
        sha256 "" fuel \
        eb99fe9afa272233c322096cf7a7aeea4c757b8954227bed873bb6ed65c0cda9 \
        "" \
        47161771 \
        25
}

run_recoil() {
    run_capi_suite_generic \
        recoil \
        RECOIL-SUITE-OK \
        tools/suites/fetch_recoil.sh \
        tools/suites/recoil_capi_harness.c \
        1 \
        sha256 "" fuel \
        e387d153391c779833d3f364c6875daf1cd81e4f252d82cf771e08b7ac2012ee \
        "" \
        1679069 \
        40
}

run_mpv() {
    run_capi_suite_generic \
        mpv MPV-SUITE-OK "" tools/suites/mpv_capi_harness.c \
        1 sha256 "" fuel \
        e8d9bd09a5ed5e36a3e993276ee81e7293cb41173f292557169bc80adba0d9e0 \
        "" 4566 0 124752 4566 95717
}

run_capi_suites() {
    run_openra
    run_aergo
    run_luanti
    run_recoil
    run_mpv
}

wave2_built=0
wave2_wasmtime=
ensure_wave2_built() {
    if [ "$wave2_built" = 1 ]; then
        return 0
    fi
    ensure_ref_built
    echo "== build external_suite for native and wasm32-wasip1"
    wave2_wasmtime=$(tools/wasm.sh runner)
    cargo build --locked --profile test-release -p luagee --example external_suite
    cargo rustc --locked --profile test-release -p luagee --example external_suite --target wasm32-wasip1 -- \
        -C link-arg=-zstack-size=$((512 << 10))
    wave2_built=1
}

run_wave2_lua() {
    local name=$1
    local stage target_dir=${CARGO_TARGET_DIR:-target}
    ensure_wave2_built
    mkdir -p temp/suites/wave2
    stage=$(mktemp -d "temp/suites/wave2/.${name}.XXXXXX")
    CLEANUP_FILES+=("$stage")
    stage_wave2 "$name" "$stage"
    python3 -I tools/suites/wave2.py verify "$name" "$stage" \
        "$target_dir/test-release/examples/external_suite" "$wave2_wasmtime" \
        "$target_dir/wasm32-wasip1/test-release/examples/external_suite.wasm" \
        "$ref_luajit_dir/luajit" "$ref_lua51_dir/lua"
}

run_factorio() {
    local golden_raw="6d17fe850ff604e0330f088e7d05fa2bfb773a5308a1d9de428cd73a98c10b3c"
    local golden_sorted="356f3c80936ae75f2fcfbf179be72ed41a17c14e81e42f4aaf81adbc3480cf54"
    local golden_fuel="10055492"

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

    local seed_b_sha seed_b_sorted seed_b_fuel gc_sha gc_sorted
    seed_b_sha=$(extract_field "$seed_b_line" raw_pairs_sha256)
    seed_b_sorted=$(extract_field "$seed_b_line" sorted_sha256)
    seed_b_fuel=$(extract_field "$seed_b_line" fuel)
    gc_sha=$(extract_field "$gc_line" raw_pairs_sha256)
    gc_sorted=$(extract_field "$gc_line" sorted_sha256)
    [ "$native_raw_sha" = "$golden_raw" ] || { echo "FAIL: Factorio raw_pairs_sha256 ($native_raw_sha) != golden ($golden_raw)" >&2; exit 1; }
    [ "$native_sorted_sha" = "$golden_sorted" ] || { echo "FAIL: Factorio sorted_sha256 ($native_sorted_sha) != golden ($golden_sorted)" >&2; exit 1; }
    [ "$native_fuel" = "$golden_fuel" ] || { echo "FAIL: Factorio fuel ($native_fuel) != golden ($golden_fuel)" >&2; exit 1; }
    [ "$native_raw_sha" = "$seed_b_sha" ] || { echo "FAIL: Factorio hash-key A != B raw_pairs_sha256" >&2; exit 1; }
    [ "$native_sorted_sha" = "$seed_b_sorted" ] || { echo "FAIL: Factorio hash-key A != B sorted_sha256" >&2; exit 1; }
    [ "$native_fuel" = "$seed_b_fuel" ] || { echo "FAIL: Factorio hash-key A != B fuel" >&2; exit 1; }
    [ "$native_raw_sha" = "$gc_sha" ] || { echo "FAIL: Factorio GcStress::Off != Incremental raw_pairs_sha256" >&2; exit 1; }
    [ "$native_sorted_sha" = "$gc_sorted" ] || { echo "FAIL: Factorio GcStress::Off != Incremental sorted_sha256" >&2; exit 1; }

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
    CLEANUP_FILES+=("$ref_meta_file")
    local ref_sorted_sha
    ref_sorted_sha=$("$luajit_bin" -joff tools/suites/factorio_ref.lua "$factorio_dir" "$serpent_file" \
        2>"$ref_meta_file" | sha256sum | awk '{print $1}')
    local ref_meta
    ref_meta=$(cat "$ref_meta_file")
    rm -f -- "$ref_meta_file"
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

run_faf() {
    local golden_raw="039422df9b60670505aad7e8ae9e30b1bc14e494edbab9f5adf2e0da86920435"
    local golden_sorted="0527512eeec90578aeacc8b22342d4863b37e3781ef79417d531094faf101914"
    local golden_eph="de8b2b07e00483fa810519f4d550ac5ac898796bc66c05003d5281f952751c90"
    local golden_fuel="199554"

    echo "== fetch FAForever/fa core Lua modules (pinned sha256)"
    local faf_dir
    faf_dir=$(tools/suites/fetch_faf.sh)

    echo "== build native faf_suite (test-release)"
    cargo build --locked --profile test-release -p luagee --example faf_suite
    local native_bin=${CARGO_TARGET_DIR:-target}/test-release/examples/faf_suite

    echo "== native: hash-key independence (seed A vs seed B) + GcStress::Incremental + golden pins"
    local native_out
    native_out=$("$native_bin" --verify-all "$faf_dir")
    printf '%s\n' "$native_out"

    local seed_a_line seed_b_line gc_line
    seed_a_line=$(printf '%s\n' "$native_out" | grep '^native-seed-A:')
    seed_b_line=$(printf '%s\n' "$native_out" | grep '^native-seed-B:')
    gc_line=$(printf '%s\n' "$native_out" | grep '^native-gc-stress-inc:')

    local native_raw_sha native_sorted_sha native_eph_sha native_fuel
    native_raw_sha=$(extract_field "$seed_a_line" raw_pairs_sha256)
    native_sorted_sha=$(extract_field "$seed_a_line" sorted_sha256)
    native_eph_sha=$(extract_field "$seed_a_line" ephemeron_sha256)
    native_fuel=$(extract_field "$seed_a_line" fuel)

    [ "$native_raw_sha" = "$golden_raw" ] || { echo "FAIL: FAF raw_pairs_sha256 ($native_raw_sha) != golden ($golden_raw)" >&2; exit 1; }
    [ "$native_sorted_sha" = "$golden_sorted" ] || { echo "FAIL: FAF sorted_sha256 ($native_sorted_sha) != golden ($golden_sorted)" >&2; exit 1; }
    [ "$native_eph_sha" = "$golden_eph" ] || { echo "FAIL: FAF ephemeron_sha256 ($native_eph_sha) != golden ($golden_eph)" >&2; exit 1; }
    [ "$native_fuel" = "$golden_fuel" ] || { echo "FAIL: FAF fuel ($native_fuel) != golden ($golden_fuel)" >&2; exit 1; }
    [ "$native_raw_sha" = "$(extract_field "$seed_b_line" raw_pairs_sha256)" ] || { echo "FAIL: FAF hash-key A != B raw_pairs_sha256" >&2; exit 1; }
    [ "$native_sorted_sha" = "$(extract_field "$seed_b_line" sorted_sha256)" ] || { echo "FAIL: FAF hash-key A != B sorted_sha256" >&2; exit 1; }
    [ "$native_eph_sha" = "$(extract_field "$seed_b_line" ephemeron_sha256)" ] || { echo "FAIL: FAF hash-key A != B ephemeron_sha256" >&2; exit 1; }
    [ "$native_fuel" = "$(extract_field "$seed_b_line" fuel)" ] || { echo "FAIL: FAF hash-key A != B fuel" >&2; exit 1; }
    [ "$native_raw_sha" = "$(extract_field "$gc_line" raw_pairs_sha256)" ] || { echo "FAIL: FAF GcStress::Off != Incremental raw_pairs_sha256" >&2; exit 1; }
    [ "$native_sorted_sha" = "$(extract_field "$gc_line" sorted_sha256)" ] || { echo "FAIL: FAF GcStress::Off != Incremental sorted_sha256" >&2; exit 1; }
    [ "$native_eph_sha" = "$(extract_field "$gc_line" ephemeron_sha256)" ] || { echo "FAIL: FAF GcStress::Off != Incremental ephemeron_sha256" >&2; exit 1; }

    echo "== wasm32-wasip1: build & run faf_suite under pinned wasmtime"
    local target=wasm32-wasip1
    rustup target list --installed | grep -qx "$target" || rustup target add "$target"
    local wasmtime_bin=$here/temp/wasm-tools/v50.0.1/wasmtime-v50.0.1-x86_64-linux/wasmtime
    if [ ! -x "$wasmtime_bin" ]; then
        tools/wasm.sh deterministic >/dev/null
    fi
    cargo rustc --locked --profile test-release -p luagee --example faf_suite --target "$target" -- \
        -C link-arg=-zstack-size=$((512 << 10))
    local wasm_bin=${CARGO_TARGET_DIR:-target}/$target/test-release/examples/faf_suite.wasm
    local wasm_out
    wasm_out=$("$wasmtime_bin" run -W max-wasm-stack=$((448 << 10)) -W timeout=600s \
        --dir "$here/temp/suites::/suites" \
        "$wasm_bin" /suites/faf)
    printf '%s\n' "$wasm_out"

    [ "$native_raw_sha" = "$(extract_field "$wasm_out" raw_pairs_sha256)" ] || { echo "FAIL: FAF native != wasm raw_pairs_sha256" >&2; exit 1; }
    [ "$native_sorted_sha" = "$(extract_field "$wasm_out" sorted_sha256)" ] || { echo "FAIL: FAF native != wasm sorted_sha256" >&2; exit 1; }
    [ "$native_eph_sha" = "$(extract_field "$wasm_out" ephemeron_sha256)" ] || { echo "FAIL: FAF native != wasm ephemeron_sha256" >&2; exit 1; }
    [ "$native_fuel" = "$(extract_field "$wasm_out" fuel)" ] || { echo "FAIL: FAF native != wasm fuel" >&2; exit 1; }

    echo "== reference LuaJIT (-joff): verify sorted FAF_SIM_RESULT SHA-256"
    local ref_out
    ref_out=$(tools/ref/build.sh)
    mapfile -t refs <<< "$ref_out"
    local luajit_bin=${refs[0]}
    local ref_meta_file
    ref_meta_file=$(mktemp)
    CLEANUP_FILES+=("$ref_meta_file")
    local ref_sorted_sha
    ref_sorted_sha=$("$luajit_bin" -joff tools/suites/faf_ref.lua "$faf_dir" \
        2>"$ref_meta_file" | sha256sum | awk '{print $1}')
    local ref_meta
    ref_meta=$(cat "$ref_meta_file")
    rm -f -- "$ref_meta_file"
    echo "ref-luajit-joff: sorted_sha256=$ref_sorted_sha $ref_meta"

    if [ "$native_sorted_sha" != "$ref_sorted_sha" ]; then
        echo "FAIL: FAF sorted_sha256 mismatch: luagee ($native_sorted_sha) != ref LuaJIT ($ref_sorted_sha)" >&2
        exit 1
    fi

    echo "FAF-SUITE-OK (raw_pairs_sha256=$native_raw_sha sorted_sha256=$native_sorted_sha ephemeron_sha256=$native_eph_sha fuel=$native_fuel)"
}

run_kividb() {
    local golden_sha="15ae776c7501b8cf9ea8b901932724ecbcd0db4263ea8f9379a8ee6cb466fb41"
    local golden_fuel="20686"

    echo "== fetch kividbio/kividb Lua scripting & parallel-scripts tests (pinned sha256)"
    local kivi_dir
    kivi_dir=$(tools/suites/fetch_kividb.sh)

    echo "== build native kividb_suite (test-release)"
    cargo build --locked --profile test-release -p luagee_mlua --example kividb_suite
    local native_bin=${CARGO_TARGET_DIR:-target}/test-release/examples/kividb_suite

    echo "== native: single-thread vs multi-thread Send + hash-key A/B + GcStress::Incremental + golden pins"
    local native_out
    native_out=$("$native_bin" --verify-all "$kivi_dir")
    printf '%s\n' "$native_out"

    local single_line mt_a_line mt_b_line gc_line
    single_line=$(printf '%s\n' "$native_out" | grep '^native-single-seed-A:')
    mt_a_line=$(printf '%s\n' "$native_out" | grep '^native-mt-send-seed-A:')
    mt_b_line=$(printf '%s\n' "$native_out" | grep '^native-mt-send-seed-B:')
    gc_line=$(printf '%s\n' "$native_out" | grep '^native-gc-stress-inc:')

    local single_sha single_fuel
    single_sha=$(extract_field "$single_line" transcript_sha256)
    single_fuel=$(extract_field "$single_line" fuel)

    [ "$single_sha" = "$golden_sha" ] || { echo "FAIL: kividb sha256 ($single_sha) != golden ($golden_sha)" >&2; exit 1; }
    [ "$single_fuel" = "$golden_fuel" ] || { echo "FAIL: kividb fuel ($single_fuel) != golden ($golden_fuel)" >&2; exit 1; }
    [ "$single_sha" = "$(extract_field "$mt_a_line" transcript_sha256)" ] || { echo "FAIL: kividb single != multi-thread Send sha256" >&2; exit 1; }
    [ "$single_fuel" = "$(extract_field "$mt_a_line" fuel)" ] || { echo "FAIL: kividb single != multi-thread Send fuel" >&2; exit 1; }
    [ "$single_sha" = "$(extract_field "$mt_b_line" transcript_sha256)" ] || { echo "FAIL: kividb hash-key A != B sha256" >&2; exit 1; }
    [ "$single_fuel" = "$(extract_field "$mt_b_line" fuel)" ] || { echo "FAIL: kividb hash-key A != B fuel" >&2; exit 1; }
    [ "$single_sha" = "$(extract_field "$gc_line" transcript_sha256)" ] || { echo "FAIL: kividb GcStress::Off != Incremental" >&2; exit 1; }

    echo "== wasm32-wasip1: build & run kividb_suite under pinned wasmtime"
    local target=wasm32-wasip1
    rustup target list --installed | grep -qx "$target" || rustup target add "$target"
    local wasmtime_bin=$here/temp/wasm-tools/v50.0.1/wasmtime-v50.0.1-x86_64-linux/wasmtime
    if [ ! -x "$wasmtime_bin" ]; then
        tools/wasm.sh deterministic >/dev/null
    fi
    cargo rustc --locked --profile test-release -p luagee_mlua --example kividb_suite --target "$target" -- \
        -C link-arg=-zstack-size=$((512 << 10))
    local wasm_bin=${CARGO_TARGET_DIR:-target}/$target/test-release/examples/kividb_suite.wasm
    local wasm_out
    wasm_out=$("$wasmtime_bin" run -W max-wasm-stack=$((448 << 10)) -W timeout=600s \
        --dir "$here/temp/suites::/suites" \
        "$wasm_bin" /suites/kividb)
    printf '%s\n' "$wasm_out"

    [ "$single_sha" = "$(extract_field "$wasm_out" transcript_sha256)" ] || { echo "FAIL: kividb native != wasm32-wasip1 sha256" >&2; exit 1; }
    [ "$single_fuel" = "$(extract_field "$wasm_out" fuel)" ] || { echo "FAIL: kividb native != wasm32-wasip1 fuel" >&2; exit 1; }

    echo "KIVIDB-SUITE-OK (transcript_sha256=$single_sha fuel=$single_fuel)"
}

case "${1:-all}" in
all)
    run_factorio
    run_faf
    run_kividb
    run_capi_suites
    for suite in libdeflate fennel mlcache jumper teal inspect awesome; do
        run_wave2_lua "$suite"
    done
    ;;
factorio)
    run_factorio
    ;;
faf)
    run_faf
    ;;
kividb)
    run_kividb
    ;;
capi)
    run_capi_suites
    ;;
openra)
    run_openra
    ;;
aergo)
    run_aergo
    ;;
luanti)
    run_luanti
    ;;
recoil)
    run_recoil
    ;;
mpv)
    run_mpv
    ;;
libdeflate|fennel|mlcache|jumper|teal|inspect|awesome)
    run_wave2_lua "$1"
    ;;
*)
    sed -n '2,/^set -euo pipefail/{/^set -euo pipefail/!p;}' "$0"
    exit 2
    ;;
esac
