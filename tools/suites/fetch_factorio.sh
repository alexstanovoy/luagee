#!/usr/bin/env bash
# Downloads pinned, checksummed external corpora for the extended Factorio data-stage suite into temp/suites/
# (gitignored, outside every Cargo package and git tree):
#   - wube/factorio-data (proprietary Wube Software copyright, NOT MIT; never vendored into git)
#   - pkulchenko/serpent (MIT; Lua pretty-printer required by Factorio's core/lualib/dataloader.lua)
#
#   tools/suites/fetch_factorio.sh
#
# Refuses any download whose SHA-256 does not match its pinned checksum. Prints the fetched root directories.
set -euo pipefail
here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd -P)
suites=$here/temp/suites

# wube/factorio-data v2.1.26 (2026-12-01)
factorio_commit=786a8fd717a95cffbcb7b26197eafa31ecdc778f
factorio_url=https://codeload.github.com/wube/factorio-data/tar.gz/$factorio_commit
factorio_sha256=64703d63eeead610de4e94f8742fe93e32e8582042ab0c09df8a4ff1e3320169
factorio_dir=$suites/factorio-data

# pkulchenko/serpent v0.303 (MIT)
serpent_commit=139fc18263bc5ffecc1729147891f1eb383046bf
serpent_url=https://raw.githubusercontent.com/pkulchenko/serpent/$serpent_commit/src/serpent.lua
serpent_sha256=e90783bf50a5f6ace6691c0607b7c5020c2bffe174d3be63a1bee3dd198b5ccd
serpent_dir=$suites/serpent

if [ ! -f "$factorio_dir/core/data.lua" ] || [ ! -f "$factorio_dir/base/data.lua" ]; then
    mkdir -p "$suites"
    fresh=$(mktemp -d "$suites/factorio.XXXXXX")
    trap 'rm -rf -- "${fresh:-}"' EXIT
    curl --fail --silent --show-error --location --proto '=https' --user-agent 'Mozilla/5.0' \
        --output "$fresh/archive.tar.gz" "$factorio_url" >&2
    if ! echo "$factorio_sha256  $fresh/archive.tar.gz" | sha256sum --check --quiet --status; then
        echo "fetch_factorio.sh: $factorio_url does not match pinned sha256 $factorio_sha256; refusing it" >&2
        exit 1
    fi
    tar --extract --gzip --file "$fresh/archive.tar.gz" --directory "$fresh" --no-same-owner
    rm -rf -- "$factorio_dir"
    mv -T -- "$fresh/factorio-data-$factorio_commit" "$factorio_dir"
    rm -rf -- "$fresh"
    trap - EXIT
fi

if [ ! -f "$serpent_dir/serpent.lua" ]; then
    mkdir -p "$suites"
    fresh=$(mktemp -d "$suites/serpent.XXXXXX")
    trap 'rm -rf -- "${fresh:-}"' EXIT
    curl --fail --silent --show-error --location --proto '=https' --user-agent 'Mozilla/5.0' \
        --output "$fresh/serpent.lua" "$serpent_url" >&2
    if ! echo "$serpent_sha256  $fresh/serpent.lua" | sha256sum --check --quiet --status; then
        echo "fetch_factorio.sh: $serpent_url does not match pinned sha256 $serpent_sha256; refusing it" >&2
        exit 1
    fi
    rm -rf -- "$serpent_dir"
    mv -T -- "$fresh" "$serpent_dir"
    trap - EXIT
fi

echo "$factorio_dir"
echo "$serpent_dir/serpent.lua"
