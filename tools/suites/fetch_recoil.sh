#!/usr/bin/env bash
# Downloads pinned, SHA-256-verified upstream RecoilEngine (SpringRTS) LuaHandler utilities &
# LuaGadgets modules into gitignored temp/suites/recoil/ (RecoilEngine is GPL-2.0; NEVER vendored
# into git or any Cargo crate).
#
#   tools/suites/fetch_recoil.sh
#
# Prints the fetched root directory on stdout. Refuses any file whose SHA-256 differs from its pin.
set -euo pipefail
here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd -P)
suites=$here/temp/suites

# beyond-all-reason/RecoilEngine (GPL-2.0), master @ 2026-12-01
recoil_commit=931a873117ca3266d2b5cc3b4a711d5f7735905b
recoil_base=https://raw.githubusercontent.com/beyond-all-reason/RecoilEngine/$recoil_commit
recoil_dir=$suites/recoil

# Format: "<sha256> <relative-path>"
entries=(
    "02011d900077f5d785d40066e43d01ef22d7d6b5ce2794325cd4a619c222326c cont/base/springcontent/LuaHandler/Utilities/table.lua"
    "772370178374b0c93471778b2e197cb0b71210d021a3aa0eeac087dae66ef77a cont/base/springcontent/LuaHandler/Utilities/vector.lua"
    "f4db47219df68b20c5b4a8992c7d54e0ff4c662bb0a76346b864ff0e0089e854 cont/base/springcontent/LuaHandler/Utilities/list.lua"
    "b31ddc67abf0a280536727887d51fbcc3be3ba21c9774a9fc4f2593b5c98c5aa cont/base/springcontent/LuaGadgets/actions.lua"
    "393b35b0f65860c89e1c18555c33867c4bca199d54f4f40457ecb413e6ca73b6 cont/base/springcontent/LuaGadgets/callins.lua"
)

verify_existing() {
    local entry sha rel
    for entry in "${entries[@]}"; do
        sha=${entry%% *}
        rel=${entry#* }
        [ -f "$recoil_dir/$rel" ] || return 1
        echo "$sha  $recoil_dir/$rel" | sha256sum --check --quiet --status || return 1
    done
    return 0
}

if ! verify_existing; then
    mkdir -p "$suites"
    fresh=$(mktemp -d "$suites/recoil.XXXXXX")
    trap 'rm -rf -- "${fresh:-}"' EXIT
    for entry in "${entries[@]}"; do
        sha=${entry%% *}
        rel=${entry#* }
        mkdir -p "$fresh/$(dirname -- "$rel")"
        curl --fail --silent --show-error --location --proto '=https' --user-agent 'Mozilla/5.0' \
            --output "$fresh/$rel" "$recoil_base/$rel" >&2
        if ! echo "$sha  $fresh/$rel" | sha256sum --check --quiet --status; then
            echo "fetch_recoil.sh: $recoil_base/$rel does not match pinned sha256 $sha; refusing it" >&2
            exit 1
        fi
    done
    rm -rf -- "$recoil_dir"
    mv -T -- "$fresh" "$recoil_dir"
    trap - EXIT
fi

echo "$recoil_dir"
