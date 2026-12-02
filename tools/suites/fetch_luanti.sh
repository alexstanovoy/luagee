#!/usr/bin/env bash
# Downloads pinned, SHA-256-verified upstream Luanti builtin/common Lua modules and busted specs
# into gitignored temp/suites/luanti/ (Luanti is LGPL-2.1; NEVER vendored into git or any Cargo crate).
#
#   tools/suites/fetch_luanti.sh
#
# Prints the fetched root directory on stdout. Refuses any file whose SHA-256 differs from its pin.
set -euo pipefail
here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd -P)
suites=$here/temp/suites

# luanti-org/luanti (LGPL-2.1), master @ 2026-12-01
luanti_commit=27be9943c1542c40def678d8322c370c7a2a0746
luanti_base=https://raw.githubusercontent.com/luanti-org/luanti/$luanti_commit
luanti_dir=$suites/luanti

# Format: "<sha256> <relative-path>"
entries=(
    "beb43d4a418dd23c05119c867ca1bcbc45958be75a710eaaf476b52d379b067a builtin/common/math.lua"
    "11a56612f98018f5afd6fbec025b2924c519d75e88c0af72914ef770d998e6cd builtin/common/vector.lua"
    "3bebb33b23ba36a0f544f51f62e4064742bf0c2a38cf97ab099fc1ad545efae4 builtin/common/vector2.lua"
    "d83916589500178cce8ccf1f1012861d421b9f94f0b675ecbc2f3460af9019e3 builtin/common/misc_helpers.lua"
    "563c01128a8be4631c923922725de19ae4e07efe471fa5f6d5c31b581f34967d builtin/common/serialize.lua"
    "4c146ead00adf02d0727d68e5625e1ac732b6948266fc5a1e35b2656bf3ef490 builtin/common/after.lua"
    "9735ff73f737b505d05ffd67e80958e27c2ee532a86f54d3fd1300f7360eff95 builtin/common/strict.lua"
    "d93f610f1e2258f22c9a565f4527b66a3b6289f7c16914e7607ab76297156095 builtin/common/metatable.lua"
    "f70f7acd7553254f84d72b77c331e72a0ca84ee257cbeba82bbebcc155e50963 builtin/common/tests/after_spec.lua"
    "11322ec8aca2b42b34628f1f436b4e9eba6412bd3f1920b9b7b6276ddd98bd17 builtin/common/tests/math_spec.lua"
    "c683a6c684a90702c9fb983806a6f752cefe83f5d2a72a4ad974e93606d7c2ed builtin/common/tests/misc_helpers_spec.lua"
    "6664958b437a3e8b59b4290c39d1b373a701bf0cb000b2a1a61949bdfad37205 builtin/common/tests/serialize_spec.lua"
    "776c464a3668edab8ed0d5b99486066db1831d5a1728a7cf161082373c2063af builtin/common/tests/vector_spec.lua"
    "a61445355e095513168c8d79838fb2a84a162a67bb9f76896e10523daa6969f5 builtin/common/tests/vector2_spec.lua"
)

verify_existing() {
    local entry sha rel
    for entry in "${entries[@]}"; do
        sha=${entry%% *}
        rel=${entry#* }
        [ -f "$luanti_dir/$rel" ] || return 1
        echo "$sha  $luanti_dir/$rel" | sha256sum --check --quiet --status || return 1
    done
    return 0
}

if ! verify_existing; then
    mkdir -p "$suites"
    fresh=$(mktemp -d "$suites/luanti.XXXXXX")
    trap 'rm -rf -- "${fresh:-}"' EXIT
    for entry in "${entries[@]}"; do
        sha=${entry%% *}
        rel=${entry#* }
        mkdir -p "$fresh/$(dirname -- "$rel")"
        curl --fail --silent --show-error --location --proto '=https' --user-agent 'Mozilla/5.0' \
            --output "$fresh/$rel" "$luanti_base/$rel" >&2
        if ! echo "$sha  $fresh/$rel" | sha256sum --check --quiet --status; then
            echo "fetch_luanti.sh: $luanti_base/$rel does not match pinned sha256 $sha; refusing it" >&2
            exit 1
        fi
    done
    rm -rf -- "$luanti_dir"
    mv -T -- "$fresh" "$luanti_dir"
    trap - EXIT
fi

echo "$luanti_dir"
