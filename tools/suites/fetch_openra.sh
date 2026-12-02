#!/usr/bin/env bash
# Downloads pinned, SHA-256-verified upstream OpenRA Lua campaign & mission scripts into
# gitignored temp/suites/openra/ (OpenRA is GPL-3.0; NEVER vendored into git or any Cargo crate).
#
#   tools/suites/fetch_openra.sh
#
# Prints the fetched root directory on stdout. Refuses any file whose SHA-256 differs from its pin.
set -euo pipefail
here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd -P)
suites=$here/temp/suites

# OpenRA/OpenRA (GPL-3.0), bleed @ 2026-11-22
openra_commit=b70cab2b43d831039b21528ac88f46180ae02b88
openra_base=https://raw.githubusercontent.com/OpenRA/OpenRA/$openra_commit
openra_dir=$suites/openra

# Format: "<sha256> <relative-path>"
entries=(
    "9c359f3efadb6361b381070a18f46040ff4436c3b0c0c73233835d5e621dd776 mods/common/scripts/utils.lua"
    "9a409ed937ed22dcfd911d4d569aa25529993856fa241f1e688fa75160f8d835 mods/cnc/scripts/campaign.lua"
    "2625e92f6cf04c329e961079c1776eca222230c03ac2b725f25d3cbe443415ca mods/ra/scripts/campaign.lua"
    "b9765e910ce3be4aea05719e030763b3210ae9674d96e9523ae455d2bb5d241d mods/cnc/maps/gdi01/gdi01.lua"
    "19411e2ec49d93097a6c624d49923a11b086560f3e5bd51a786066fee8b06788 mods/cnc/maps/gdi02/gdi02.lua"
    "727fdea9829dcb0d56e5b83cf6e88c5dc996a56be52447d7c2f278314c7ccb0f mods/cnc/maps/gdi03/gdi03.lua"
    "1a5367ad2e8da168686f88f3a2337c920f89ea9185fe434e56b2786dfdbf2944 mods/cnc/maps/nod01/nod01.lua"
    "22f50b94bb3fc211ff42d932d899dd459dfd3b4228efab9025d548917e76b62a mods/ra/maps/soviet-01/soviet01.lua"
)

verify_existing() {
    local entry sha rel
    for entry in "${entries[@]}"; do
        sha=${entry%% *}
        rel=${entry#* }
        [ -f "$openra_dir/$rel" ] || return 1
        echo "$sha  $openra_dir/$rel" | sha256sum --check --quiet --status || return 1
    done
    return 0
}

if ! verify_existing; then
    mkdir -p "$suites"
    fresh=$(mktemp -d "$suites/openra.XXXXXX")
    trap 'rm -rf -- "${fresh:-}"' EXIT
    for entry in "${entries[@]}"; do
        sha=${entry%% *}
        rel=${entry#* }
        mkdir -p "$fresh/$(dirname -- "$rel")"
        curl --fail --silent --show-error --location --proto '=https' --user-agent 'Mozilla/5.0' \
            --output "$fresh/$rel" "$openra_base/$rel" >&2
        if ! echo "$sha  $fresh/$rel" | sha256sum --check --quiet --status; then
            echo "fetch_openra.sh: $openra_base/$rel does not match pinned sha256 $sha; refusing it" >&2
            exit 1
        fi
    done
    rm -rf -- "$openra_dir"
    mv -T -- "$fresh" "$openra_dir"
    trap - EXIT
fi

echo "$openra_dir"
